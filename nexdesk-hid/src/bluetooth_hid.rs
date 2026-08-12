use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use bluer::{
    agent::Agent,
    l2cap::{SeqPacket, SeqPacketListener, Socket, SocketAddr},
    rfcomm::{Profile, Role},
    Address, AddressType, Uuid,
};
use color_eyre::eyre::{bail, eyre, Result, WrapErr};
use tokio::sync::mpsc;

use crate::{
    hid::{HidReport, SLICEMK_REPORT_DESCRIPTOR},
    input::{self, CaptureOptions},
    keyboard::InputReportMerger,
    routing::{Destination, HidRouter, ReportRouting, RouteAction},
    session::{self, ChannelExit, ChannelLifecycle},
    usb_keyboard::{self, UsbKeyboardEvent, UsbKeyboardId},
};

// BlueZ's input plugin already owns the standard HID profile UUID because it
// receives the physical keyboard. A private registration UUID lets the same
// daemon publish our manual SDP record, whose service class remains standard HID.
const PROFILE_REGISTRATION_UUID: Uuid = Uuid::from_u128(0x4e65_7864_6573_6b2d_4849_442d_5052_4f46);
const HID_CONTROL_PSM: u16 = 0x0011;
const HID_INTERRUPT_PSM: u16 = 0x0013;
const HID_DEVICE_CLASS: &str = "0x0025C0";

pub struct ServerOptions {
    pub adapter: String,
    pub alias: String,
    pub pairing_window: Option<Duration>,
}

pub struct RoutingOptions {
    pub destinations: Vec<Destination>,
    pub selected: String,
    pub route_state: Option<PathBuf>,
    pub input: CaptureOptions,
    pub usb_keyboards: bool,
}

pub fn serve(options: ServerOptions) -> Result<()> {
    serve_with_routing(options, None)
}

pub fn serve_routed(options: ServerOptions, routing: RoutingOptions) -> Result<()> {
    serve_with_routing(options, Some(routing))
}

fn serve_with_routing(options: ServerOptions, routing: Option<RoutingOptions>) -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .wrap_err("failed to create Bluetooth runtime")?
        .block_on(serve_async(options, routing))
}

fn select_adapter_name<'a>(selector: &str, adapters: &'a [(String, Address)]) -> Option<&'a str> {
    if let Some((name, _)) = adapters.iter().find(|(name, _)| name == selector) {
        return Some(name);
    }
    let address = selector.parse::<Address>().ok()?;
    adapters
        .iter()
        .find(|(_, candidate)| *candidate == address)
        .map(|(name, _)| name.as_str())
}

pub(crate) async fn resolve_adapter_name(
    session: &bluer::Session,
    selector: &str,
) -> Result<String> {
    let mut adapters = Vec::new();
    for name in session
        .adapter_names()
        .await
        .wrap_err("failed to enumerate Bluetooth adapters")?
    {
        let adapter = session
            .adapter(&name)
            .wrap_err_with(|| format!("Bluetooth adapter {name:?} disappeared"))?;
        let address = adapter
            .address()
            .await
            .wrap_err_with(|| format!("failed to read Bluetooth adapter {name:?} address"))?;
        adapters.push((name, address));
    }
    select_adapter_name(selector, &adapters)
        .map(str::to_owned)
        .ok_or_else(|| {
            let available = adapters
                .iter()
                .map(|(name, address)| format!("{name} ({address})"))
                .collect::<Vec<_>>()
                .join(", ");
            eyre!("Bluetooth adapter {selector:?} is unavailable; available adapters: {available}")
        })
}

async fn serve_async(options: ServerOptions, routing: Option<RoutingOptions>) -> Result<()> {
    let session = bluer::Session::new()
        .await
        .wrap_err("failed to connect to BlueZ")?;
    let adapter_name = resolve_adapter_name(&session, &options.adapter).await?;
    drop(crate::hci_monitor::start(&adapter_name).link_faults);
    let adapter = session
        .adapter(&adapter_name)
        .wrap_err_with(|| format!("Bluetooth adapter {adapter_name:?} is unavailable"))?;
    adapter
        .set_powered(true)
        .await
        .wrap_err("failed to power Bluetooth adapter")?;
    adapter
        .set_alias(options.alias.clone())
        .await
        .wrap_err("failed to set Bluetooth alias")?;

    // BlueZ's profile registry is global across controllers. Advertise SDP only
    // during an explicit pairing window so the keyboard and trackpad identities
    // cannot leak their descriptors onto each other's adapter.
    let _agent = if options.pairing_window.is_some() {
        Some(
            session
                .register_agent(Agent {
                    request_default: true,
                    ..Default::default()
                })
                .await
                .wrap_err("failed to register the Bluetooth pairing agent")?,
        )
    } else {
        None
    };
    let _profile = if options.pairing_window.is_some() {
        Some(
            session
                .register_profile(Profile {
                    uuid: PROFILE_REGISTRATION_UUID,
                    name: Some(options.alias.clone()),
                    role: Some(Role::Server),
                    require_authentication: Some(true),
                    require_authorization: Some(false),
                    auto_connect: Some(true),
                    service_record: Some(service_record(&options.alias)),
                    ..Default::default()
                })
                .await
                .wrap_err("failed to register the Bluetooth HID profile")?,
        )
    } else {
        None
    };

    let address = adapter
        .address()
        .await
        .wrap_err("failed to read Bluetooth adapter address")?;
    let control = SeqPacketListener::bind(SocketAddr::new(
        address,
        AddressType::BrEdr,
        HID_CONTROL_PSM,
    ))
    .await
    .wrap_err("failed to listen on the HID control channel")?;
    let interrupt = SeqPacketListener::bind(SocketAddr::new(
        address,
        AddressType::BrEdr,
        HID_INTERRUPT_PSM,
    ))
    .await
    .wrap_err("failed to listen on the HID interrupt channel")?;

    adapter
        .set_pairable_timeout(0)
        .await
        .wrap_err("failed to configure the pairable timeout")?;
    adapter
        .set_discoverable_timeout(0)
        .await
        .wrap_err("failed to configure the discoverable timeout")?;
    if let Some(window) = options.pairing_window {
        adapter
            .set_pairable(true)
            .await
            .wrap_err("failed to enable Bluetooth pairing")?;
        adapter
            .set_discoverable(true)
            .await
            .wrap_err("failed to make the HID keyboard discoverable")?;
        println!(
            "bluetooth-hid adapter={} address={} alias={:?} pairing_seconds={}",
            adapter_name,
            address,
            options.alias,
            window.as_secs()
        );
        let pairing_adapter = adapter.clone();
        let pairing_adapter_name = adapter_name.clone();
        tokio::spawn(async move {
            tokio::time::sleep(window).await;
            let _ = pairing_adapter.set_discoverable(false).await;
            let _ = pairing_adapter.set_pairable(false).await;
            let _ = set_device_class(&pairing_adapter_name);
            println!("bluetooth-hid pairing_window=closed");
        });
    } else {
        adapter
            .set_discoverable(false)
            .await
            .wrap_err("failed to disable Bluetooth discovery")?;
        adapter
            .set_pairable(false)
            .await
            .wrap_err("failed to disable Bluetooth pairing")?;
        println!(
            "bluetooth-hid adapter={} address={} alias={:?} pairing=disabled",
            adapter_name, address, options.alias
        );
    }
    // Profile and adapter property changes make BlueZ recalculate the class.
    set_device_class(&adapter_name)?;
    println!(
        "bluetooth-hid listening control_psm=0x{HID_CONTROL_PSM:04x} interrupt_psm=0x{HID_INTERRUPT_PSM:04x}"
    );

    if let Some(routing) = routing {
        serve_routing_loop(&control, &interrupt, address, routing).await?;
    } else {
        serve_transport_loop(&control, &interrupt).await?;
    }

    adapter.set_discoverable(false).await.ok();
    adapter.set_pairable(false).await.ok();
    Ok(())
}

async fn serve_transport_loop(
    control: &SeqPacketListener,
    interrupt: &SeqPacketListener,
) -> Result<()> {
    loop {
        tokio::select! {
            result = control.accept() => {
                let (socket, peer) = result.wrap_err("failed to accept an HID control connection")?;
                let session_id = session::next_session_id();
                println!("bluetooth-hid peer={} session={session_id} channel=control direction=inbound state=connected", peer.addr);
                tokio::spawn(handle_control(socket, peer.addr.to_string(), session_id, "inbound"));
            }
            result = interrupt.accept() => {
                let (socket, peer) = result.wrap_err("failed to accept an HID interrupt connection")?;
                let session_id = session::next_session_id();
                println!("bluetooth-hid peer={} session={session_id} channel=interrupt direction=inbound state=connected", peer.addr);
                tokio::spawn(handle_interrupt(socket, peer.addr.to_string(), session_id, "inbound"));
            }
            result = tokio::signal::ctrl_c() => {
                result.wrap_err("failed to listen for the shutdown signal")?;
                println!("bluetooth-hid shutdown=signal");
                return Ok(());
            }
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum InputSource {
    SliceMk,
    Usb(UsbKeyboardId),
}

#[derive(Debug)]
enum RouterEvent {
    Report {
        source: InputSource,
        report: HidReport,
    },
    InputConnected {
        source: InputSource,
        name: String,
    },
    InputDisconnected {
        source: InputSource,
        name: String,
        error: String,
    },
}

struct PeerChannel {
    id: u64,
    reports: mpsc::UnboundedSender<HidReport>,
}

enum PeerEvent {
    Connected {
        address: String,
        id: u64,
        reports: mpsc::UnboundedSender<HidReport>,
    },
    Disconnected {
        address: String,
        id: u64,
    },
}

async fn serve_routing_loop(
    control: &SeqPacketListener,
    interrupt: &SeqPacketListener,
    local_address: Address,
    options: RoutingOptions,
) -> Result<()> {
    let remote_addresses = options
        .destinations
        .iter()
        .map(|destination| {
            destination.address.parse::<Address>().wrap_err_with(|| {
                format!(
                    "invalid Bluetooth address for routing destination {:?}",
                    destination.label
                )
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut router = HidRouter::new(options.destinations)?;
    let mut input_reports = InputReportMerger::default();
    let initial_actions = router.select(&options.selected)?;
    if let Some(path) = options.route_state.as_deref() {
        publish_selected(path, &options.selected)?;
    }
    println!("keyboard-route selected={} state=initial", options.selected);

    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let input_event_tx = event_tx.clone();
    let slicemk_options = options.input.clone();
    std::thread::Builder::new()
        .name("keyboard-input".to_owned())
        .spawn(move || {
            let mut waiting_reported = false;
            loop {
                let mut connected = false;
                let ready_tx = input_event_tx.clone();
                let callback_tx = input_event_tx.clone();
                let source_name = slicemk_options.name.clone();
                let ready_name = source_name.clone();
                let result = input::capture(
                    slicemk_options.clone(),
                    || {
                        connected = true;
                        ready_tx
                            .send(RouterEvent::InputConnected {
                                source: InputSource::SliceMk,
                                name: ready_name.clone(),
                            })
                            .map_err(|_| eyre!("keyboard router stopped"))
                    },
                    move |report| {
                        callback_tx
                            .send(RouterEvent::Report {
                                source: InputSource::SliceMk,
                                report,
                            })
                            .map_err(|_| eyre!("keyboard router stopped"))
                    },
                );
                let error = result
                    .map(|()| "keyboard capture stopped unexpectedly".to_owned())
                    .unwrap_or_else(|error| format!("{error:#}"));
                if (connected || !waiting_reported)
                    && input_event_tx
                        .send(RouterEvent::InputDisconnected {
                            source: InputSource::SliceMk,
                            name: source_name,
                            error,
                        })
                        .is_err()
                {
                    return;
                }
                waiting_reported = true;
                std::thread::sleep(Duration::from_secs(1));
            }
        })
        .wrap_err("failed to start the SliceMK input thread")?;

    if options.usb_keyboards {
        let usb_event_tx = event_tx.clone();
        std::thread::Builder::new()
            .name("usb-keyboard-monitor".to_owned())
            .spawn(move || {
                let result = usb_keyboard::capture_hotplugged(move |event| {
                    let event = match event {
                        UsbKeyboardEvent::Connected { id, name } => RouterEvent::InputConnected {
                            source: InputSource::Usb(id),
                            name,
                        },
                        UsbKeyboardEvent::Report { id, report } => RouterEvent::Report {
                            source: InputSource::Usb(id),
                            report,
                        },
                        UsbKeyboardEvent::Disconnected { id, name, error } => {
                            RouterEvent::InputDisconnected {
                                source: InputSource::Usb(id),
                                name,
                                error,
                            }
                        }
                    };
                    usb_event_tx
                        .send(event)
                        .map_err(|_| eyre!("keyboard router stopped"))
                });
                if let Err(error) = result {
                    crate::diagnostics::error(format!(
                        "keyboard-route input=usb state=monitor-stopped error={error:#}"
                    ));
                }
            })
            .wrap_err("failed to start the USB keyboard monitor thread")?;
        println!("keyboard-route input=usb state=watching");
    }

    let (peer_event_tx, mut peer_event_rx) = mpsc::unbounded_channel();
    for remote_address in remote_addresses {
        tokio::spawn(maintain_outbound_host(
            local_address,
            remote_address,
            peer_event_tx.clone(),
        ));
    }

    let mut peers: BTreeMap<String, PeerChannel> = BTreeMap::new();
    for action in initial_actions {
        dispatch(&mut peers, action);
    }

    loop {
        tokio::select! {
            result = control.accept() => {
                let (socket, peer) = result.wrap_err("failed to accept an HID control connection")?;
                let session_id = session::next_session_id();
                println!("bluetooth-hid peer={} session={session_id} channel=control direction=inbound state=connected", peer.addr);
                tokio::spawn(handle_control(socket, peer.addr.to_string(), session_id, "inbound"));
            }
            result = interrupt.accept() => {
                let (socket, peer) = result.wrap_err("failed to accept an HID interrupt connection")?;
                let peer = peer.addr.to_string();
                let id = session::next_session_id();
                println!("bluetooth-hid peer={peer} session={id} channel=interrupt direction=inbound state=connected");
                let (report_tx, report_rx) = mpsc::unbounded_channel();
                peers.insert(peer.clone(), PeerChannel { id, reports: report_tx });
                let disconnected_tx = peer_event_tx.clone();
                tokio::spawn(async move {
                    handle_routed_interrupt(socket, peer.clone(), report_rx, id, "inbound").await;
                    let _ = disconnected_tx.send(PeerEvent::Disconnected { address: peer, id });
                });
            }
            event = peer_event_rx.recv() => match event {
                Some(PeerEvent::Connected { address, id, reports }) => {
                    peers.insert(address, PeerChannel { id, reports });
                }
                Some(PeerEvent::Disconnected { address, id }) => {
                    if peers.get(&address).is_some_and(|peer| peer.id == id) {
                        peers.remove(&address);
                    }
                }
                None => bail!("Bluetooth host connection manager stopped unexpectedly"),
            },
            event = event_rx.recv() => match event {
                Some(RouterEvent::Report { source, report }) => {
                    if let Some(report) = input_reports.apply(source, report) {
                        route_input_report(
                            &mut router,
                            &mut peers,
                            report,
                            options.route_state.as_deref(),
                        )?;
                    }
                }
                Some(RouterEvent::InputConnected { source, name }) => {
                    log_input_connected(&source, &name);
                }
                Some(RouterEvent::InputDisconnected { source, name, error }) => {
                    for report in input_reports.remove(&source) {
                        route_input_report(
                            &mut router,
                            &mut peers,
                            report,
                            options.route_state.as_deref(),
                        )?;
                    }
                    log_input_disconnected(&source, &name, &error);
                }
                None => bail!("keyboard routing event source stopped unexpectedly"),
            },
            result = tokio::signal::ctrl_c() => {
                result.wrap_err("failed to listen for the shutdown signal")?;
                for action in router.release_selected() {
                    dispatch(&mut peers, action);
                }
                println!("bluetooth-hid shutdown=signal");
                return Ok(());
            }
        }
    }
}

fn route_input_report(
    router: &mut HidRouter,
    peers: &mut BTreeMap<String, PeerChannel>,
    report: HidReport,
    route_state: Option<&Path>,
) -> Result<()> {
    match router.apply_report_with_hotkeys(report)? {
        ReportRouting::None => {}
        ReportRouting::Report(action) => dispatch(peers, action),
        ReportRouting::Force { label, actions } => {
            for action in actions {
                dispatch(peers, action);
            }
            if let Some(path) = route_state {
                publish_selected(path, &label)?;
            }
            println!("keyboard-route selected={label} source=shortcut state=switched");
        }
    }
    Ok(())
}

fn log_input_connected(source: &InputSource, name: &str) {
    match source {
        InputSource::SliceMk => {
            println!("keyboard-route input=slicemk name={name:?} state=connected");
        }
        InputSource::Usb(id) => {
            println!(
                "keyboard-route input=usb device={:?} name={name:?} state=connected",
                id.path()
            );
        }
    }
}

fn log_input_disconnected(source: &InputSource, name: &str, error: &str) {
    match source {
        InputSource::SliceMk => crate::diagnostics::error(format!(
            "keyboard-route input=slicemk name={name:?} state=waiting error={error:?}"
        )),
        InputSource::Usb(id) => crate::diagnostics::error(format!(
            "keyboard-route input=usb device={:?} name={name:?} state=disconnected error={error:?}",
            id.path()
        )),
    }
}

async fn maintain_outbound_host(
    local_address: Address,
    remote_address: Address,
    peer_events: mpsc::UnboundedSender<PeerEvent>,
) {
    let peer = remote_address.to_string();
    loop {
        match connect_hid_host(local_address, remote_address).await {
            Ok((control, interrupt)) => {
                let id = session::next_session_id();
                let started = Instant::now();
                let (report_tx, report_rx) = mpsc::unbounded_channel();
                if peer_events
                    .send(PeerEvent::Connected {
                        address: peer.clone(),
                        id,
                        reports: report_tx,
                    })
                    .is_err()
                {
                    crate::diagnostics::event(format!(
                        "bluetooth-hid peer={peer} session={id} channels=control,interrupt direction=outbound state=disconnected cause=router-stopped duration_ms=0"
                    ));
                    return;
                }
                println!(
                    "bluetooth-hid peer={peer} session={id} channels=control,interrupt direction=outbound state=connected"
                );

                let (trigger_channel, exit) = tokio::select! {
                    exit = handle_control(control, peer.clone(), id, "outbound") => ("control", exit),
                    exit = handle_routed_interrupt(interrupt, peer.clone(), report_rx, id, "outbound") => ("interrupt", exit),
                };
                session::log_paired_disconnect(
                    "bluetooth-hid",
                    &peer,
                    id,
                    "outbound",
                    started,
                    trigger_channel,
                    &exit,
                );
                let _ = peer_events.send(PeerEvent::Disconnected {
                    address: peer.clone(),
                    id,
                });
            }
            Err(error) => {
                crate::diagnostics::error(format!(
                    "bluetooth-hid peer={peer} direction=outbound state=retry error={error:#}"
                ));
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn connect_hid_host(
    local_address: Address,
    remote_address: Address,
) -> Result<(SeqPacket, SeqPacket)> {
    async fn connect_channel(
        local_address: Address,
        remote_address: Address,
        psm: u16,
    ) -> Result<SeqPacket> {
        let socket = Socket::<SeqPacket>::new_seq_packet()
            .wrap_err("failed to create an outbound L2CAP socket")?;
        socket
            .bind(SocketAddr::new(local_address, AddressType::BrEdr, 0))
            .wrap_err("failed to bind an outbound L2CAP socket to the HID adapter")?;
        tokio::time::timeout(
            Duration::from_secs(5),
            socket.connect(SocketAddr::new(remote_address, AddressType::BrEdr, psm)),
        )
        .await
        .wrap_err_with(|| format!("timed out connecting outbound HID PSM 0x{psm:04x}"))?
        .wrap_err_with(|| format!("failed to connect outbound HID PSM 0x{psm:04x}"))
    }

    let control = connect_channel(local_address, remote_address, HID_CONTROL_PSM).await?;
    let interrupt = connect_channel(local_address, remote_address, HID_INTERRUPT_PSM).await?;
    Ok((control, interrupt))
}

fn publish_selected(path: &Path, label: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).wrap_err_with(|| {
            format!(
                "failed to create route-state directory {}",
                parent.display()
            )
        })?;
    }
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, format!("{label}\n")).wrap_err_with(|| {
        format!(
            "failed to write temporary route state {}",
            temporary.display()
        )
    })?;
    fs::rename(&temporary, path)
        .wrap_err_with(|| format!("failed to publish route state {}", path.display()))
}

fn dispatch(peers: &mut BTreeMap<String, PeerChannel>, action: RouteAction) {
    let Some(peer) = peers.get(&action.address) else {
        eprintln!(
            "keyboard-route destination={} reason={:?} state=unavailable",
            action.address, action.reason
        );
        return;
    };
    if peer.reports.send(action.report).is_err() {
        peers.remove(&action.address);
        crate::diagnostics::error(format!(
            "keyboard-route destination={} reason={:?} state=disconnected cause=routing-queue-closed",
            action.address, action.reason
        ));
    }
}

async fn handle_control(
    socket: SeqPacket,
    peer: String,
    session_id: u64,
    direction: &'static str,
) -> ChannelExit {
    let mut lifecycle = ChannelLifecycle::new(
        "bluetooth-hid",
        peer.clone(),
        session_id,
        "control",
        direction,
    );
    let mut buffer = [0_u8; 64];
    loop {
        match socket.recv(&mut buffer).await {
            Ok(0) => return lifecycle.finish(ChannelExit::normal("peer-closed")),
            Ok(length) => {
                lifecycle.received(length);
                let packet = &buffer[..length];
                println!("bluetooth-hid peer={peer} channel=control received={packet:02x?}");
                if let Some(response) = control_response(packet) {
                    if let Err(error) = socket.send(response).await {
                        return lifecycle.finish(ChannelExit::error("send-error", error));
                    }
                    lifecycle.sent(response.len());
                }
            }
            Err(error) => {
                return lifecycle.finish(ChannelExit::error("receive-error", error));
            }
        }
    }
}

fn control_response(packet: &[u8]) -> Option<&'static [u8]> {
    match packet.first().copied()? {
        0x70 | 0x71 => Some(&[0x00]),
        transaction if transaction & 0xf0 == 0x50 => Some(&[0x00]),
        _ => None,
    }
}

async fn handle_interrupt(
    socket: SeqPacket,
    peer: String,
    session_id: u64,
    direction: &'static str,
) -> ChannelExit {
    let mut lifecycle = ChannelLifecycle::new(
        "bluetooth-hid",
        peer.clone(),
        session_id,
        "interrupt",
        direction,
    );
    for report in HidReport::neutral_reports() {
        let packet = report.interrupt_packet();
        if let Err(error) = socket.send(packet.as_slice()).await {
            return lifecycle.finish(ChannelExit::error("initialization-send-error", error));
        }
        lifecycle.sent(packet.len());
    }

    let mut buffer = [0_u8; 64];
    loop {
        match socket.recv(&mut buffer).await {
            Ok(0) => return lifecycle.finish(ChannelExit::normal("peer-closed")),
            Ok(length) => {
                lifecycle.received(length);
                log_interrupt_input(&peer, &buffer[..length]);
            }
            Err(error) => {
                return lifecycle.finish(ChannelExit::error("receive-error", error));
            }
        }
    }
}

async fn handle_routed_interrupt(
    socket: SeqPacket,
    peer: String,
    mut reports: mpsc::UnboundedReceiver<HidReport>,
    session_id: u64,
    direction: &'static str,
) -> ChannelExit {
    let mut lifecycle = ChannelLifecycle::new(
        "bluetooth-hid",
        peer.clone(),
        session_id,
        "interrupt",
        direction,
    );
    for report in HidReport::neutral_reports() {
        let packet = report.interrupt_packet();
        if let Err(error) = socket.send(packet.as_slice()).await {
            return lifecycle.finish(ChannelExit::error("initialization-send-error", error));
        }
        lifecycle.sent(packet.len());
    }

    let mut buffer = [0_u8; 64];
    loop {
        tokio::select! {
            result = socket.recv(&mut buffer) => match result {
                Ok(0) => return lifecycle.finish(ChannelExit::normal("peer-closed")),
                Ok(length) => {
                    lifecycle.received(length);
                    log_interrupt_input(&peer, &buffer[..length]);
                }
                Err(error) => {
                    return lifecycle.finish(ChannelExit::error("receive-error", error));
                }
            },
            report = reports.recv() => match report {
                Some(report) => {
                    let packet = report.interrupt_packet();
                    if let Err(error) = socket.send(packet.as_slice()).await {
                        return lifecycle.finish(ChannelExit::error("send-error", error));
                    }
                    lifecycle.sent(packet.len());
                }
                None => return lifecycle.finish(ChannelExit::normal("routing-queue-closed")),
            }
        }
    }
}

fn log_interrupt_input(peer: &str, packet: &[u8]) {
    if packet.len() >= 3 && packet[0] == 0xa2 && packet[1] == 1 {
        println!("bluetooth-hid peer={peer} leds=0x{:02x}", packet[2]);
    } else {
        println!("bluetooth-hid peer={peer} channel=interrupt received={packet:02x?}");
    }
}

fn set_device_class(adapter: &str) -> Result<()> {
    let status = Command::new("hciconfig")
        .args([adapter, "class", HID_DEVICE_CLASS])
        .status()
        .wrap_err("failed to run hciconfig; install the BlueZ utilities")?;
    if !status.success() {
        bail!("hciconfig failed to set {adapter} device class to {HID_DEVICE_CLASS}");
    }
    Ok(())
}

fn service_record(product: &str) -> String {
    let product = xml_escape(product);
    let descriptor = SLICEMK_REPORT_DESCRIPTOR
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<String>();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" ?>
<record>
  <attribute id="0x0001"><sequence><uuid value="0x1124" /></sequence></attribute>
  <attribute id="0x0004"><sequence>
    <sequence><uuid value="0x0100" /><uint16 value="0x0011" /></sequence>
    <sequence><uuid value="0x0011" /></sequence>
  </sequence></attribute>
  <attribute id="0x0005"><sequence><uuid value="0x1002" /></sequence></attribute>
  <attribute id="0x0006"><sequence><uint16 value="0x656E" /><uint16 value="0x006A" /><uint16 value="0x0100" /></sequence></attribute>
  <attribute id="0x0009"><sequence><sequence><uuid value="0x1124" /><uint16 value="0x0100" /></sequence></sequence></attribute>
  <attribute id="0x000D"><sequence><sequence>
    <sequence><uuid value="0x0100" /><uint16 value="0x0013" /></sequence>
    <sequence><uuid value="0x0011" /></sequence>
  </sequence></sequence></attribute>
  <attribute id="0x0100"><text value="{product}" /></attribute>
  <attribute id="0x0101"><text value="Manual Bluetooth HID input switch" /></attribute>
  <attribute id="0x0102"><text value="Nexdesk" /></attribute>
  <attribute id="0x0200"><uint16 value="0x0100" /></attribute>
  <attribute id="0x0201"><uint16 value="0x0111" /></attribute>
  <attribute id="0x0202"><uint8 value="0xC0" /></attribute>
  <attribute id="0x0203"><uint8 value="0x00" /></attribute>
  <attribute id="0x0204"><boolean value="true" /></attribute>
  <attribute id="0x0205"><boolean value="true" /></attribute>
  <attribute id="0x0206"><sequence><sequence><uint8 value="0x22" /><text encoding="hex" value="{descriptor}" /></sequence></sequence></attribute>
  <attribute id="0x0207"><sequence><sequence><uint16 value="0x0409" /><uint16 value="0x0100" /></sequence></sequence></attribute>
  <attribute id="0x020B"><uint16 value="0x0100" /></attribute>
  <attribute id="0x020C"><uint16 value="0x0C80" /></attribute>
  <attribute id="0x020D"><boolean value="true" /></attribute>
  <attribute id="0x020E"><boolean value="true" /></attribute>
  <attribute id="0x020F"><uint16 value="0x0640" /></attribute>
  <attribute id="0x0210"><uint16 value="0x0320" /></attribute>
</record>"#
    )
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_adapter_by_stable_address_after_hci_names_swap() {
        let adapters = vec![
            ("hci0".to_owned(), "6C:4C:BC:B5:44:FE".parse().unwrap()),
            ("hci1".to_owned(), "88:A2:9E:5E:6D:88".parse().unwrap()),
        ];
        assert_eq!(
            select_adapter_name("88:A2:9E:5E:6D:88", &adapters),
            Some("hci1")
        );
        assert_eq!(select_adapter_name("hci0", &adapters), Some("hci0"));
        assert_eq!(select_adapter_name("hci9", &adapters), None);
    }

    #[test]
    fn publishes_route_state_atomically() {
        let directory =
            std::env::temp_dir().join(format!("nexdesk-route-state-test-{}", std::process::id()));
        let path = directory.join("selected");
        let _ = fs::remove_dir_all(&directory);

        publish_selected(&path, "right").unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "right\n");
        assert!(!path.with_extension("tmp").exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn service_record_contains_composite_hid_descriptor() {
        let record = service_record("Nexdesk Keyboard");
        assert!(record.contains("0x0011"));
        assert!(record.contains("0x0013"));
        assert!(record.contains("05010906A1018501"));
        assert!(record.contains("050C0901A1018502"));
        assert!(record.contains("05010902A1018503"));
        assert!(record.contains("id=\"0x0202\"><uint8 value=\"0xC0\""));
        assert!(record.contains("Nexdesk Keyboard"));
        assert_eq!(HID_DEVICE_CLASS, "0x0025C0");
    }

    #[test]
    fn acknowledges_hid_control_and_set_report_requests() {
        assert_eq!(control_response(&[0x71]), Some(&[0x00][..]));
        assert_eq!(
            control_response(&[0x53, 0xc6, 0x01, 0x12, 0x02, 0x2c]),
            Some(&[0x00][..])
        );
        assert_eq!(control_response(&[0x41, 0x90]), None);
    }

    #[test]
    fn service_record_escapes_product_name() {
        let record = service_record("A&B <Keyboard>");
        assert!(record.contains("A&amp;B &lt;Keyboard&gt;"));
        assert!(!record.contains("A&B <Keyboard>"));
    }
}

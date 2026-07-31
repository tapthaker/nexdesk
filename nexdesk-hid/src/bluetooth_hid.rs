use std::{
    collections::BTreeMap,
    process::Command,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use bluer::{
    agent::Agent,
    l2cap::{Security, SecurityLevel, SeqPacket, SeqPacketListener, Socket, SocketAddr},
    rfcomm::{Profile, Role},
    Address, AddressType, Uuid,
};
use color_eyre::eyre::{bail, eyre, Result, WrapErr};
use tokio::sync::mpsc;

use crate::{
    hid::{
        KeyboardReport, KeyboardState, KEYBOARD_REPORT_DESCRIPTOR, TRACKPAD_ENABLE_MULTITOUCH,
        TRACKPAD_RELEASE_PACKET, TRACKPAD_REPORT_DESCRIPTOR,
    },
    input::{self, CaptureOptions},
    routing::{Destination, KeyRouting, KeyboardRouter, RouteAction, RouteReason},
};

// BlueZ's input plugin already owns the standard HID profile UUID because it
// receives the physical keyboard. A private registration UUID lets the same
// daemon publish our manual SDP record, whose service class remains standard HID.
const PROFILE_REGISTRATION_UUID: Uuid = Uuid::from_u128(0x4e65_7864_6573_6b2d_4849_442d_5052_4f46);
const PNP_REGISTRATION_UUID: Uuid = Uuid::from_u128(0x4e65_7864_6573_6b2d_504e_502d_5052_4f46);
const HID_CONTROL_PSM: u16 = 0x0011;
const HID_INTERRUPT_PSM: u16 = 0x0013;
const COMPOSITE_INPUT_DEVICE_CLASS: &str = "0x0025C0";

pub struct ServerOptions {
    pub adapter: String,
    pub alias: String,
    pub pairing_window: Option<Duration>,
}

pub struct RoutingOptions {
    pub destinations: Vec<Destination>,
    pub selected: String,
    pub trackpad: Address,
    pub input: CaptureOptions,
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

async fn resolve_adapter_name(session: &bluer::Session, selector: &str) -> Result<String> {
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

    let _agent = session
        .register_agent(Agent {
            request_default: true,
            ..Default::default()
        })
        .await
        .wrap_err("failed to register the Bluetooth pairing agent")?;
    let _pnp_profile = session
        .register_profile(Profile {
            uuid: PNP_REGISTRATION_UUID,
            name: Some("Apple Magic Trackpad identity".to_owned()),
            service_record: Some(pnp_service_record()),
            ..Default::default()
        })
        .await
        .wrap_err("failed to register the Magic Trackpad PnP identity")?;
    let _profile = session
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
        .wrap_err("failed to register the Bluetooth HID profile")?;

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
                println!("bluetooth-hid peer={} channel=control state=connected", peer.addr);
                tokio::spawn(handle_control(socket, peer.addr.to_string()));
            }
            result = interrupt.accept() => {
                let (socket, peer) = result.wrap_err("failed to accept an HID interrupt connection")?;
                println!("bluetooth-hid peer={} channel=interrupt state=connected", peer.addr);
                tokio::spawn(handle_interrupt(socket, peer.addr.to_string()));
            }
            result = tokio::signal::ctrl_c() => {
                result.wrap_err("failed to listen for the shutdown signal")?;
                println!("bluetooth-hid shutdown=signal");
                return Ok(());
            }
        }
    }
}

#[derive(Debug)]
enum RouterEvent {
    Key { code: u16, value: i32 },
    InputConnected,
    InputDisconnected(String),
    TrackpadPacket(Vec<u8>),
    TrackpadDisconnected,
}

struct PeerChannel {
    id: u64,
    reports: mpsc::UnboundedSender<Vec<u8>>,
}

enum PeerEvent {
    Connected {
        address: String,
        id: u64,
        reports: mpsc::UnboundedSender<Vec<u8>>,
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
    let mut router = KeyboardRouter::new(options.destinations)?;
    let initial_actions = router.select(&options.selected)?;
    println!("keyboard-route selected={} state=initial", options.selected);

    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let input_event_tx = event_tx.clone();
    std::thread::Builder::new()
        .name("keyboard-input".to_owned())
        .spawn(move || {
            let mut waiting_reported = false;
            loop {
                let mut connected = false;
                let ready_tx = input_event_tx.clone();
                let callback_tx = input_event_tx.clone();
                let result = input::capture(
                    options.input.clone(),
                    || {
                        connected = true;
                        ready_tx
                            .send(RouterEvent::InputConnected)
                            .map_err(|_| eyre!("keyboard router stopped"))
                    },
                    move |code, value| {
                        callback_tx
                            .send(RouterEvent::Key { code, value })
                            .map_err(|_| eyre!("keyboard router stopped"))
                    },
                );
                let error = result
                    .map(|()| "keyboard capture stopped unexpectedly".to_owned())
                    .unwrap_or_else(|error| format!("{error:#}"));
                if (connected || !waiting_reported)
                    && input_event_tx
                        .send(RouterEvent::InputDisconnected(error))
                        .is_err()
                {
                    return;
                }
                waiting_reported = true;
                std::thread::sleep(Duration::from_secs(1));
            }
        })
        .wrap_err("failed to start the keyboard input thread")?;

    let connection_gate = Arc::new(tokio::sync::Mutex::new(()));
    let trackpad_address = options.trackpad;
    let trackpad_event_tx = event_tx.clone();
    tokio::spawn(maintain_trackpad(
        local_address,
        trackpad_address,
        trackpad_event_tx,
        connection_gate.clone(),
    ));

    let (peer_event_tx, mut peer_event_rx) = mpsc::unbounded_channel();
    let next_connection_id = Arc::new(AtomicU64::new(1));
    for remote_address in remote_addresses {
        tokio::spawn(maintain_outbound_host(
            local_address,
            remote_address,
            next_connection_id.clone(),
            peer_event_tx.clone(),
            connection_gate.clone(),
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
                println!("bluetooth-hid peer={} channel=control state=connected", peer.addr);
                tokio::spawn(handle_control(socket, peer.addr.to_string()));
            }
            result = interrupt.accept() => {
                let (socket, peer) = result.wrap_err("failed to accept an HID interrupt connection")?;
                let peer = peer.addr.to_string();
                let id = next_connection_id.fetch_add(1, Ordering::Relaxed);
                println!("bluetooth-hid peer={peer} channel=interrupt direction=inbound state=connected");
                let (report_tx, report_rx) = mpsc::unbounded_channel();
                peers.insert(peer.clone(), PeerChannel { id, reports: report_tx });
                let disconnected_tx = peer_event_tx.clone();
                tokio::spawn(async move {
                    handle_routed_interrupt(socket, peer.clone(), report_rx).await;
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
                Some(RouterEvent::Key { code, value }) => {
                    match router.apply_linux_key_with_hotkeys(code, value)? {
                        KeyRouting::None => {}
                        KeyRouting::Report(action) => dispatch(&mut peers, action),
                        KeyRouting::Force { label, actions } => {
                            for action in actions {
                                dispatch(&mut peers, action);
                            }
                            println!("keyboard-route selected={label} source=shortcut state=switched");
                        }
                    }
                }
                Some(RouterEvent::InputConnected) => {
                    println!("keyboard-route input=connected");
                }
                Some(RouterEvent::InputDisconnected(error)) => {
                    if let Some(action) = router.release_selected() {
                        dispatch(&mut peers, action);
                    }
                    eprintln!("keyboard-route input=waiting error={error}");
                }
                Some(RouterEvent::TrackpadPacket(packet)) => {
                    if let Some(address) = router.selected_address() {
                        dispatch_packet(&mut peers, address, packet, "trackpad");
                    }
                }
                Some(RouterEvent::TrackpadDisconnected) => {
                    if let Some(address) = router.selected_address() {
                        dispatch_packet(
                            &mut peers,
                            address,
                            TRACKPAD_RELEASE_PACKET.to_vec(),
                            "trackpad-release",
                        );
                    }
                }
                None => bail!("keyboard routing event source stopped unexpectedly"),
            },
            result = tokio::signal::ctrl_c() => {
                result.wrap_err("failed to listen for the shutdown signal")?;
                println!("bluetooth-hid shutdown=signal");
                return Ok(());
            }
        }
    }
}

async fn maintain_trackpad(
    local_address: Address,
    trackpad_address: Address,
    events: mpsc::UnboundedSender<RouterEvent>,
    connection_gate: Arc<tokio::sync::Mutex<()>>,
) {
    let trackpad = trackpad_address.to_string();
    loop {
        let connection = {
            let _guard = connection_gate.lock().await;
            connect_hid_host(local_address, trackpad_address, Some(SecurityLevel::Medium)).await
        };
        match connection {
            Ok((control, interrupt)) => {
                if let Err(error) = enable_trackpad_multitouch(&control).await {
                    eprintln!(
                        "trackpad peer={trackpad} state=initialization-failed error={error:#}"
                    );
                } else {
                    println!("trackpad peer={trackpad} mode=native-multitouch state=connected");
                    // Keep the control socket alive but do not poll it: this device
                    // reports an idle receive timeout even while its interrupt stream
                    // remains healthy.
                    let _control = control;
                    let mut interrupt_buffer = [0_u8; 512];
                    loop {
                        match interrupt.recv(&mut interrupt_buffer).await {
                            Ok(0) => break,
                            Ok(length) => {
                                let packet = interrupt_buffer[..length].to_vec();
                                if events.send(RouterEvent::TrackpadPacket(packet)).is_err() {
                                    return;
                                }
                            }
                            Err(error) => {
                                eprintln!(
                                    "trackpad peer={trackpad} channel=interrupt error={error}"
                                );
                                break;
                            }
                        }
                    }
                }
            }
            Err(error) => {
                eprintln!("trackpad peer={trackpad} state=retry error={error:#}");
            }
        }
        if events.send(RouterEvent::TrackpadDisconnected).is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn enable_trackpad_multitouch(control: &SeqPacket) -> Result<()> {
    control
        .send(TRACKPAD_ENABLE_MULTITOUCH)
        .await
        .wrap_err("failed to send the native multitouch feature report")?;
    let mut response = [0_u8; 16];
    let length = tokio::time::timeout(Duration::from_secs(2), control.recv(&mut response))
        .await
        .wrap_err("timed out enabling native multitouch reports")?
        .wrap_err("failed to receive the native multitouch handshake")?;
    if response[..length] != [0x00] {
        bail!(
            "trackpad rejected native multitouch mode: {:02x?}",
            &response[..length]
        );
    }
    Ok(())
}

async fn maintain_outbound_host(
    local_address: Address,
    remote_address: Address,
    next_connection_id: Arc<AtomicU64>,
    peer_events: mpsc::UnboundedSender<PeerEvent>,
    connection_gate: Arc<tokio::sync::Mutex<()>>,
) {
    let peer = remote_address.to_string();
    loop {
        let connection = {
            let _guard = connection_gate.lock().await;
            connect_hid_host(local_address, remote_address, None).await
        };
        match connection {
            Ok((control, interrupt)) => {
                let id = next_connection_id.fetch_add(1, Ordering::Relaxed);
                let (report_tx, report_rx) = mpsc::unbounded_channel();
                if peer_events
                    .send(PeerEvent::Connected {
                        address: peer.clone(),
                        id,
                        reports: report_tx,
                    })
                    .is_err()
                {
                    return;
                }
                println!(
                    "bluetooth-hid peer={peer} channels=control,interrupt direction=outbound state=connected"
                );

                tokio::select! {
                    _ = handle_control(control, peer.clone()) => {}
                    _ = handle_routed_interrupt(interrupt, peer.clone(), report_rx) => {}
                }
                let _ = peer_events.send(PeerEvent::Disconnected {
                    address: peer.clone(),
                    id,
                });
            }
            Err(error) => {
                eprintln!(
                    "bluetooth-hid peer={peer} direction=outbound state=retry error={error:#}"
                );
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn connect_hid_host(
    local_address: Address,
    remote_address: Address,
    security_level: Option<SecurityLevel>,
) -> Result<(SeqPacket, SeqPacket)> {
    async fn connect_channel(
        local_address: Address,
        remote_address: Address,
        psm: u16,
        security_level: Option<SecurityLevel>,
    ) -> Result<SeqPacket> {
        let socket = Socket::<SeqPacket>::new_seq_packet()
            .wrap_err("failed to create an outbound L2CAP socket")?;
        if let Some(level) = security_level {
            socket
                .set_security(Security { level, key_size: 0 })
                .wrap_err("failed to require authenticated L2CAP security")?;
        }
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

    let control = connect_channel(
        local_address,
        remote_address,
        HID_CONTROL_PSM,
        security_level,
    )
    .await?;
    let interrupt = connect_channel(
        local_address,
        remote_address,
        HID_INTERRUPT_PSM,
        security_level,
    )
    .await?;
    Ok((control, interrupt))
}

fn dispatch(peers: &mut BTreeMap<String, PeerChannel>, action: RouteAction) {
    let address = action.address;
    let reason = action.reason;
    if matches!(
        reason,
        RouteReason::HandoffRelease | RouteReason::DestinationInitialize
    ) {
        dispatch_packet(
            peers,
            &address,
            TRACKPAD_RELEASE_PACKET.to_vec(),
            "trackpad-handoff",
        );
    }
    dispatch_packet(
        peers,
        &address,
        action.report.interrupt_packet().to_vec(),
        &format!("keyboard-{reason:?}"),
    );
}

fn dispatch_packet(
    peers: &mut BTreeMap<String, PeerChannel>,
    address: &str,
    packet: Vec<u8>,
    source: &str,
) {
    let Some(peer) = peers.get(address) else {
        eprintln!("hid-route destination={address} source={source} state=unavailable");
        return;
    };
    if peer.reports.send(packet).is_err() {
        peers.remove(address);
        eprintln!("hid-route destination={address} source={source} state=disconnected");
    }
}

async fn handle_control(socket: SeqPacket, peer: String) {
    let mut buffer = [0_u8; 64];
    loop {
        match socket.recv(&mut buffer).await {
            Ok(0) => break,
            Ok(length) => {
                let packet = &buffer[..length];
                println!("bluetooth-hid peer={peer} channel=control received={packet:02x?}");
                match packet {
                    [0x43, 0xf1, ..] => {
                        let _ = socket.send(&[0xa3, 0xf1, 0x02, 0x01]).await;
                    }
                    [transaction, ..]
                        if matches!(*transaction, 0x70 | 0x71) || transaction & 0xf0 == 0x50 =>
                    {
                        let _ = socket.send(&[0x00]).await;
                    }
                    _ => {}
                }
            }
            Err(error) => {
                eprintln!("bluetooth-hid peer={peer} channel=control error={error}");
                break;
            }
        }
    }
    println!("bluetooth-hid peer={peer} channel=control state=disconnected");
}

async fn handle_interrupt(socket: SeqPacket, peer: String) {
    let release_report = KeyboardState::default().release_all().interrupt_packet();
    if let Err(error) = socket.send(&release_report).await {
        eprintln!("bluetooth-hid peer={peer} channel=interrupt initialization_error={error}");
        return;
    }

    let mut buffer = [0_u8; 64];
    loop {
        match socket.recv(&mut buffer).await {
            Ok(0) => break,
            Ok(length) => log_interrupt_input(&peer, &buffer[..length]),
            Err(error) => {
                eprintln!("bluetooth-hid peer={peer} channel=interrupt error={error}");
                break;
            }
        }
    }
    println!("bluetooth-hid peer={peer} channel=interrupt state=disconnected");
}

async fn handle_routed_interrupt(
    socket: SeqPacket,
    peer: String,
    mut reports: mpsc::UnboundedReceiver<Vec<u8>>,
) {
    let release_report = KeyboardReport::default().interrupt_packet();
    if let Err(error) = socket.send(&release_report).await {
        eprintln!("bluetooth-hid peer={peer} channel=interrupt initialization_error={error}");
        return;
    }

    let mut buffer = [0_u8; 64];
    loop {
        tokio::select! {
            result = socket.recv(&mut buffer) => match result {
                Ok(0) => break,
                Ok(length) => log_interrupt_input(&peer, &buffer[..length]),
                Err(error) => {
                    eprintln!("bluetooth-hid peer={peer} channel=interrupt error={error}");
                    break;
                }
            },
            report = reports.recv() => match report {
                Some(report) => {
                    if let Err(error) = socket.send(&report).await {
                        eprintln!("bluetooth-hid peer={peer} channel=interrupt send_error={error}");
                        break;
                    }
                }
                None => break,
            }
        }
    }
    println!("bluetooth-hid peer={peer} channel=interrupt state=disconnected");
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
        .args([adapter, "class", COMPOSITE_INPUT_DEVICE_CLASS])
        .status()
        .wrap_err("failed to run hciconfig; install the BlueZ utilities")?;
    if !status.success() {
        bail!("hciconfig failed to set {adapter} device class to {COMPOSITE_INPUT_DEVICE_CLASS}");
    }
    Ok(())
}

fn service_record(product: &str) -> String {
    let product = xml_escape(product);
    // Keep Apple's descriptor first so host-specific descriptor fixups retain
    // the offsets used by the native Magic Trackpad driver.
    let descriptor = TRACKPAD_REPORT_DESCRIPTOR
        .iter()
        .chain(KEYBOARD_REPORT_DESCRIPTOR)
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
  <attribute id="0x0101"><text value="Keyboard and native Magic Trackpad proxy" /></attribute>
  <attribute id="0x0102"><text value="Apple Inc." /></attribute>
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

fn pnp_service_record() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" ?>
<record>
  <attribute id="0x0001"><sequence><uuid value="0x1200" /></sequence></attribute>
  <attribute id="0x0004"><sequence>
    <sequence><uuid value="0x0100" /><uint16 value="0x0001" /></sequence>
    <sequence><uuid value="0x0001" /></sequence>
  </sequence></attribute>
  <attribute id="0x0005"><sequence><uuid value="0x1002" /></sequence></attribute>
  <attribute id="0x0006"><sequence><uint16 value="0x656E" /><uint16 value="0x006A" /><uint16 value="0x0100" /></sequence></attribute>
  <attribute id="0x0009"><sequence><sequence><uuid value="0x1200" /><uint16 value="0x0103" /></sequence></sequence></attribute>
  <attribute id="0x0200"><uint16 value="0x0103" /></attribute>
  <attribute id="0x0201"><uint16 value="0x004C" /></attribute>
  <attribute id="0x0202"><uint16 value="0x0265" /></attribute>
  <attribute id="0x0203"><uint16 value="0x0318" /></attribute>
  <attribute id="0x0204"><boolean value="true" /></attribute>
  <attribute id="0x0205"><uint16 value="0x0001" /></attribute>
</record>"#
        .to_owned()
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
    fn service_record_contains_hid_channels_and_descriptor() {
        let record = service_record("Nexdesk Keyboard");
        assert!(record.contains("0x0011"));
        assert!(record.contains("0x0013"));
        assert!(record.contains("05010902A1018502"));
        assert!(record.contains("05010906A1018501"));
        assert!(record.find("05010902A1018502") < record.find("05010906A1018501"));
        assert!(record.contains("Nexdesk Keyboard"));
        let pnp = pnp_service_record();
        assert!(pnp.contains("0x004C"));
        assert!(pnp.contains("0x0265"));
    }

    #[test]
    fn service_record_escapes_product_name() {
        let record = service_record("A&B <Keyboard>");
        assert!(record.contains("A&amp;B &lt;Keyboard&gt;"));
        assert!(!record.contains("A&B <Keyboard>"));
    }
}

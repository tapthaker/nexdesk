use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use bluer::{
    agent::Agent,
    l2cap::{Security, SecurityLevel, SeqPacket, SeqPacketListener, Socket, SocketAddr},
    rfcomm::{Profile, Role},
    Address, AddressType, Uuid,
};
use color_eyre::eyre::{bail, eyre, Result, WrapErr};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{
    bluetooth_hid::resolve_adapter_name,
    hid::{TRACKPAD_ENABLE_MULTITOUCH, TRACKPAD_RELEASE_PACKET, TRACKPAD_REPORT_DESCRIPTOR},
    routing::Destination,
};

const PROFILE_REGISTRATION_UUID: Uuid = Uuid::from_u128(0x4e65_7864_6573_6b2d_5450_4144_5052_4f46);
const PNP_REGISTRATION_UUID: Uuid = Uuid::from_u128(0x4e65_7864_6573_6b2d_5450_4144_504e_5021);
const HID_CONTROL_PSM: u16 = 0x0011;
const HID_INTERRUPT_PSM: u16 = 0x0013;
const TRACKPAD_DEVICE_CLASS: &str = "0x002580";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
const ROUTE_POLL_INTERVAL: Duration = Duration::from_millis(20);
const TRACKPAD_FORWARD_INTERVAL: Duration = Duration::from_micros(16_667);

pub struct ServerOptions {
    pub adapter: String,
    pub alias: String,
    pub pairing_window: Option<Duration>,
}

pub struct RoutingOptions {
    pub destinations: Vec<Destination>,
    pub trackpad: Address,
    pub route_state: PathBuf,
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
        .wrap_err("failed to create trackpad Bluetooth runtime")?
        .block_on(serve_async(options, routing))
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
        .wrap_err("failed to power trackpad Bluetooth adapter")?;
    adapter
        .set_alias(options.alias.clone())
        .await
        .wrap_err("failed to set trackpad Bluetooth alias")?;

    let _agent = if options.pairing_window.is_some() {
        Some(
            session
                .register_agent(Agent {
                    request_default: true,
                    ..Default::default()
                })
                .await
                .wrap_err("failed to register the trackpad pairing agent")?,
        )
    } else {
        None
    };
    // BlueZ advertises registered profiles on every controller. Keep the Apple
    // records scoped in time to explicit trackpad pairing windows; bonded hosts
    // reconnect directly to the address and PSMs without another SDP query.
    let _pnp_profile = if options.pairing_window.is_some() {
        Some(
            session
                .register_profile(Profile {
                    uuid: PNP_REGISTRATION_UUID,
                    name: Some("Apple Magic Trackpad identity".to_owned()),
                    service_record: Some(pnp_service_record()),
                    ..Default::default()
                })
                .await
                .wrap_err("failed to register the Magic Trackpad PnP identity")?,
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
                .wrap_err("failed to register the trackpad HID profile")?,
        )
    } else {
        None
    };

    let address = adapter
        .address()
        .await
        .wrap_err("failed to read trackpad adapter address")?;
    let control = SeqPacketListener::bind(SocketAddr::new(
        address,
        AddressType::BrEdr,
        HID_CONTROL_PSM,
    ))
    .await
    .wrap_err("failed to listen on the trackpad HID control channel")?;
    let interrupt = SeqPacketListener::bind(SocketAddr::new(
        address,
        AddressType::BrEdr,
        HID_INTERRUPT_PSM,
    ))
    .await
    .wrap_err("failed to listen on the trackpad HID interrupt channel")?;

    configure_pairing(&adapter, options.pairing_window, &adapter_name).await?;
    set_device_class(&adapter_name)?;
    println!(
        "trackpad-hid adapter={} address={} alias={:?} listening=0x{HID_CONTROL_PSM:04x},0x{HID_INTERRUPT_PSM:04x}",
        adapter_name, address, options.alias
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

async fn configure_pairing(
    adapter: &bluer::Adapter,
    window: Option<Duration>,
    adapter_name: &str,
) -> Result<()> {
    adapter.set_pairable_timeout(0).await?;
    adapter.set_discoverable_timeout(0).await?;
    if let Some(window) = window {
        adapter.set_pairable(true).await?;
        adapter.set_discoverable(true).await?;
        println!("trackpad-hid pairing_seconds={}", window.as_secs());
        let adapter = adapter.clone();
        let adapter_name = adapter_name.to_owned();
        tokio::spawn(async move {
            tokio::time::sleep(window).await;
            let _ = adapter.set_discoverable(false).await;
            let _ = adapter.set_pairable(false).await;
            let _ = set_device_class(&adapter_name);
            println!("trackpad-hid pairing_window=closed");
        });
    } else {
        adapter.set_discoverable(false).await?;
        adapter.set_pairable(false).await?;
        println!("trackpad-hid pairing=disabled");
    }
    Ok(())
}

async fn serve_transport_loop(
    control: &SeqPacketListener,
    interrupt: &SeqPacketListener,
) -> Result<()> {
    let (_source_tx, source_rx) = watch::channel(None);
    loop {
        tokio::select! {
            result = control.accept() => {
                let (socket, peer) = result.wrap_err("failed to accept a trackpad control connection")?;
                tokio::spawn(handle_host_control(socket, peer.addr.to_string(), source_rx.clone()));
            }
            result = interrupt.accept() => {
                let (socket, peer) = result.wrap_err("failed to accept a trackpad interrupt connection")?;
                tokio::spawn(handle_transport_interrupt(socket, peer.addr.to_string()));
            }
            result = tokio::signal::ctrl_c() => {
                result.wrap_err("failed to listen for shutdown")?;
                return Ok(());
            }
        }
    }
}

#[derive(Debug)]
struct PhysicalRequest {
    packet: Vec<u8>,
    response: oneshot::Sender<std::result::Result<Vec<u8>, String>>,
}

type PhysicalSender = mpsc::Sender<PhysicalRequest>;

#[derive(Debug)]
struct RoutedPacket {
    bytes: Vec<u8>,
    received_at: Instant,
}

impl RoutedPacket {
    fn now(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            received_at: Instant::now(),
        }
    }
}

#[derive(Debug)]
enum SourceEvent {
    Packet(RoutedPacket),
    Disconnected,
}

enum InboundSourceChannel {
    Control(SeqPacket),
    Interrupt(SeqPacket),
}

struct PeerChannel {
    id: u64,
    packets: mpsc::UnboundedSender<RoutedPacket>,
}

enum PeerEvent {
    Connected {
        address: String,
        id: u64,
        packets: mpsc::UnboundedSender<RoutedPacket>,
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
    let destinations = destination_map(&options.destinations)?;
    let remote_addresses = destinations
        .values()
        .map(|address| address.parse::<Address>().map_err(|error| eyre!(error)))
        .collect::<Result<Vec<_>>>()?;
    let mut selected = read_route_state(&options.route_state)?;
    if !destinations.contains_key(&selected) {
        bail!("route state selected unknown destination {selected:?}");
    }
    println!("trackpad-route selected={selected} state=initial");

    let connection_gate = Arc::new(tokio::sync::Mutex::new(()));
    let trackpad_address = options.trackpad;
    let (source_event_tx, mut source_event_rx) = mpsc::unbounded_channel();
    let (source_tx, source_rx) = watch::channel::<Option<PhysicalSender>>(None);
    let (inbound_source_tx, inbound_source_rx) = mpsc::unbounded_channel();
    tokio::spawn(maintain_physical_trackpad(
        local_address,
        trackpad_address,
        source_event_tx,
        source_tx,
        inbound_source_rx,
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
            source_rx.clone(),
            connection_gate.clone(),
        ));
    }

    let mut peers = BTreeMap::new();
    let mut route_poll = tokio::time::interval(ROUTE_POLL_INTERVAL);
    route_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            result = control.accept() => {
                let (socket, peer) = result.wrap_err("failed to accept a trackpad control connection")?;
                if peer.addr == trackpad_address {
                    println!("trackpad-source peer={} channel=control direction=inbound state=connected", peer.addr);
                    let _ = inbound_source_tx.send(InboundSourceChannel::Control(socket));
                } else {
                    tokio::spawn(handle_host_control(socket, peer.addr.to_string(), source_rx.clone()));
                }
            }
            result = interrupt.accept() => {
                let (socket, peer) = result.wrap_err("failed to accept a trackpad interrupt connection")?;
                if peer.addr == trackpad_address {
                    println!("trackpad-source peer={} channel=interrupt direction=inbound state=connected", peer.addr);
                    let _ = inbound_source_tx.send(InboundSourceChannel::Interrupt(socket));
                } else {
                    let peer = peer.addr.to_string();
                    let id = next_connection_id.fetch_add(1, Ordering::Relaxed);
                    let (packet_tx, packet_rx) = mpsc::unbounded_channel();
                    peers.insert(peer.clone(), PeerChannel { id, packets: packet_tx });
                    let disconnected_tx = peer_event_tx.clone();
                    tokio::spawn(async move {
                        handle_routed_interrupt(socket, peer.clone(), packet_rx).await;
                        let _ = disconnected_tx.send(PeerEvent::Disconnected { address: peer, id });
                    });
                }
            }
            event = peer_event_rx.recv() => match event {
                Some(PeerEvent::Connected { address, id, packets }) => {
                    peers.insert(address, PeerChannel { id, packets });
                }
                Some(PeerEvent::Disconnected { address, id }) => {
                    if peers.get(&address).is_some_and(|peer| peer.id == id) {
                        peers.remove(&address);
                    }
                }
                None => bail!("trackpad host connection manager stopped unexpectedly"),
            },
            event = source_event_rx.recv() => match event {
                Some(SourceEvent::Packet(packet)) => {
                    if let Some(address) = destinations.get(&selected) {
                        dispatch_packet(&mut peers, address, packet, "native-report");
                    }
                }
                Some(SourceEvent::Disconnected) => {
                    if let Some(address) = destinations.get(&selected) {
                        dispatch_packet(
                            &mut peers,
                            address,
                            RoutedPacket::now(TRACKPAD_RELEASE_PACKET.to_vec()),
                            "physical-disconnect",
                        );
                    }
                }
                None => bail!("physical trackpad connection manager stopped unexpectedly"),
            },
            _ = route_poll.tick() => {
                match read_route_state(&options.route_state) {
                    Ok(label) if label != selected && destinations.contains_key(&label) => {
                        if let Some(address) = destinations.get(&selected) {
                            dispatch_packet(
                                &mut peers,
                                address,
                                RoutedPacket::now(TRACKPAD_RELEASE_PACKET.to_vec()),
                                "handoff-release",
                            );
                        }
                        selected = label;
                        if let Some(address) = destinations.get(&selected) {
                            dispatch_packet(
                                &mut peers,
                                address,
                                RoutedPacket::now(TRACKPAD_RELEASE_PACKET.to_vec()),
                                "handoff-initialize",
                            );
                        }
                        println!("trackpad-route selected={selected} source=route-state state=switched");
                    }
                    Ok(_) => {}
                    Err(error) => eprintln!("trackpad-route route-state error={error:#}"),
                }
            }
            result = tokio::signal::ctrl_c() => {
                result.wrap_err("failed to listen for shutdown")?;
                return Ok(());
            }
        }
    }
}

fn destination_map(destinations: &[Destination]) -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for destination in destinations {
        if destination.label.is_empty() || destination.address.is_empty() {
            bail!("trackpad routing destinations require non-empty labels and addresses");
        }
        if result
            .insert(destination.label.clone(), destination.address.clone())
            .is_some()
        {
            bail!(
                "duplicate trackpad destination label {:?}",
                destination.label
            );
        }
    }
    if result.is_empty() {
        bail!("at least one trackpad destination is required");
    }
    Ok(result)
}

fn read_route_state(path: &Path) -> Result<String> {
    let label = std::fs::read_to_string(path)
        .wrap_err_with(|| format!("failed to read route state {}", path.display()))?;
    let label = label.trim();
    if label.is_empty() {
        bail!("route state {} is empty", path.display());
    }
    Ok(label.to_owned())
}

async fn maintain_physical_trackpad(
    local_address: Address,
    trackpad_address: Address,
    events: mpsc::UnboundedSender<SourceEvent>,
    source_tx: watch::Sender<Option<PhysicalSender>>,
    mut inbound: mpsc::UnboundedReceiver<InboundSourceChannel>,
    connection_gate: Arc<tokio::sync::Mutex<()>>,
) {
    let peer = trackpad_address.to_string();
    loop {
        let connection = match receive_inbound_source(&mut inbound).await {
            Some(connection) => {
                println!("trackpad-source peer={peer} channels=control,interrupt direction=inbound state=connected");
                Ok(connection)
            }
            None => {
                let _guard = connection_gate.lock().await;
                connect_hid_peer(local_address, trackpad_address, Some(SecurityLevel::Medium)).await
            }
        };
        match connection {
            Ok((control, interrupt)) => match enable_multitouch(&control).await {
                Ok(()) => {
                    let (request_tx, request_rx) = mpsc::channel(16);
                    source_tx.send_replace(Some(request_tx));
                    println!("trackpad-source peer={peer} mode=native-multitouch state=connected");
                    run_physical_connection(control, interrupt, request_rx, &events, &peer).await;
                }
                Err(error) => {
                    eprintln!(
                        "trackpad-source peer={peer} state=initialization-failed error={error:#}"
                    );
                }
            },
            Err(error) => {
                eprintln!("trackpad-source peer={peer} state=retry error={error:#}");
            }
        }
        source_tx.send_replace(None);
        if events.send(SourceEvent::Disconnected).is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn receive_inbound_source(
    inbound: &mut mpsc::UnboundedReceiver<InboundSourceChannel>,
) -> Option<(SeqPacket, SeqPacket)> {
    let deadline = tokio::time::sleep(Duration::from_secs(1));
    tokio::pin!(deadline);
    let mut control = None;
    let mut interrupt = None;
    loop {
        tokio::select! {
            channel = inbound.recv() => match channel {
                Some(InboundSourceChannel::Control(socket)) => control = Some(socket),
                Some(InboundSourceChannel::Interrupt(socket)) => interrupt = Some(socket),
                None => return None,
            },
            _ = &mut deadline => return None,
        }
        if control.is_some() && interrupt.is_some() {
            return Some((control.take().unwrap(), interrupt.take().unwrap()));
        }
    }
}

async fn run_physical_connection(
    control: SeqPacket,
    interrupt: SeqPacket,
    requests: mpsc::Receiver<PhysicalRequest>,
    events: &mpsc::UnboundedSender<SourceEvent>,
    peer: &str,
) {
    force_active_link(&interrupt, peer, "source-interrupt");
    let mut interrupt_buffer = [0_u8; 512];
    let mut report_count = 0_u64;
    let mut observed_report_ids = BTreeSet::new();
    let control_worker = run_physical_control(control, requests, peer);
    tokio::pin!(control_worker);
    loop {
        tokio::select! {
            result = interrupt.recv(&mut interrupt_buffer) => match result {
                Ok(0) => return,
                Ok(length) => {
                    report_count += 1;
                    let packet = RoutedPacket::now(interrupt_buffer[..length].to_vec());
                    let report_id = packet.bytes.get(1).copied().unwrap_or_default();
                    let should_log =
                        observed_report_ids.insert(report_id) || should_log_report_count(report_count);
                    if events.send(SourceEvent::Packet(packet)).is_err() {
                        return;
                    }
                    if should_log {
                        println!(
                            "trackpad-source peer={peer} reports={report_count} report_id=0x{report_id:02x} bytes={length}"
                        );
                    }
                }
                Err(error) => {
                    eprintln!("trackpad-source peer={peer} channel=interrupt error={error}");
                    return;
                }
            },
            () = &mut control_worker => return,
        }
    }
}

async fn run_physical_control(
    control: SeqPacket,
    mut requests: mpsc::Receiver<PhysicalRequest>,
    peer: &str,
) {
    let mut control_ready = true;
    while let Some(request) = requests.recv().await {
        if !control_ready {
            let _ = request.response.send(Err(
                "physical trackpad control channel is not ready".to_owned()
            ));
            continue;
        }
        let response = transact_control(&control, &request.packet)
            .await
            .map_err(|error| format!("{error:#}"));
        if let Err(error) = &response {
            control_ready = false;
            eprintln!("trackpad-source peer={peer} channel=control state=not-ready error={error}");
        }
        let _ = request.response.send(response);
    }
}

async fn transact_control(control: &SeqPacket, packet: &[u8]) -> Result<Vec<u8>> {
    control
        .send(packet)
        .await
        .wrap_err("failed to forward a host control request to the physical trackpad")?;
    let mut response = [0_u8; 512];
    let length = tokio::time::timeout(CONTROL_TIMEOUT, control.recv(&mut response))
        .await
        .wrap_err("timed out waiting for the physical trackpad control response")?
        .wrap_err("failed to receive the physical trackpad control response")?;
    if length == 0 {
        bail!("physical trackpad closed its control channel");
    }
    Ok(response[..length].to_vec())
}

async fn enable_multitouch(control: &SeqPacket) -> Result<()> {
    let response = transact_control(control, TRACKPAD_ENABLE_MULTITOUCH).await?;
    if response != [0x00] {
        bail!("trackpad rejected native multitouch mode: {response:02x?}");
    }
    Ok(())
}

async fn maintain_outbound_host(
    local_address: Address,
    remote_address: Address,
    next_connection_id: Arc<AtomicU64>,
    peer_events: mpsc::UnboundedSender<PeerEvent>,
    mut source_rx: watch::Receiver<Option<PhysicalSender>>,
    connection_gate: Arc<tokio::sync::Mutex<()>>,
) {
    let peer = remote_address.to_string();
    loop {
        while source_rx.borrow().is_none() {
            if source_rx.changed().await.is_err() {
                return;
            }
        }
        let connection = {
            let _guard = connection_gate.lock().await;
            connect_hid_peer(local_address, remote_address, None).await
        };
        match connection {
            Ok((control, interrupt)) => {
                let id = next_connection_id.fetch_add(1, Ordering::Relaxed);
                let (packet_tx, packet_rx) = mpsc::unbounded_channel();
                if peer_events
                    .send(PeerEvent::Connected {
                        address: peer.clone(),
                        id,
                        packets: packet_tx,
                    })
                    .is_err()
                {
                    return;
                }
                println!("trackpad-hid peer={peer} channels=control,interrupt direction=outbound state=connected");
                tokio::select! {
                    _ = handle_host_control(control, peer.clone(), source_rx.clone()) => {}
                    _ = handle_routed_interrupt(interrupt, peer.clone(), packet_rx) => {}
                }
                let _ = peer_events.send(PeerEvent::Disconnected {
                    address: peer.clone(),
                    id,
                });
            }
            Err(error) => {
                eprintln!(
                    "trackpad-hid peer={peer} direction=outbound state=retry error={error:#}"
                );
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn connect_hid_peer(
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
        let socket = Socket::<SeqPacket>::new_seq_packet()?;
        if let Some(level) = security_level {
            socket.set_security(Security { level, key_size: 0 })?;
        }
        socket.bind(SocketAddr::new(local_address, AddressType::BrEdr, 0))?;
        let socket = tokio::time::timeout(
            CONNECT_TIMEOUT,
            socket.connect(SocketAddr::new(remote_address, AddressType::BrEdr, psm)),
        )
        .await
        .wrap_err_with(|| format!("timed out connecting HID PSM 0x{psm:04x}"))??;
        Ok(socket)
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

#[derive(Default)]
struct VirtualControlState {
    selector: Option<u8>,
}

fn virtual_control_response(packet: &[u8], state: &mut VirtualControlState) -> Option<Vec<u8>> {
    if matches!(packet.first(), Some(0x70 | 0x71)) {
        return Some(vec![0x00]);
    }
    if packet.first().is_some_and(|header| header >> 4 == 0x05) {
        if let [0x53, 0xff, selector] = packet {
            state.selector = Some(*selector);
        }
        return Some(vec![0x00]);
    }
    match packet {
        [0x41, 0x90] => Some(vec![0xa1, 0x90, 0x00, 0x64]),
        [0x41, 0xf0] if state.selector == Some(0x90) => Some(vec![0xa1, 0xf0, 0x90, 0x00, 0x64]),
        [0x43, 0x4a] => Some(vec![0xa3, 0x4a, 0x01, 0x01]),
        [0x43, 0xf0] => virtual_f0_response(state.selector),
        [0x43, 0xf1] => virtual_f1_response(state.selector),
        _ => None,
    }
}

fn virtual_f0_response(selector: Option<u8>) -> Option<Vec<u8>> {
    let payload: &[u8] = match selector? {
        0x14 => &[0x14, 0x21],
        0x34 => &[
            0x34, 0x03, 0x18, 0x03, 0x00, 0x81, 0x2a, 0x90, 0x96, 0x9a, 0x00, 0x25, 0x94, 0x4d,
            0x61, 0x67, 0x69, 0x63, 0x20, 0x54, 0x72, 0x61, 0x63, 0x6b, 0x70, 0x61, 0x64, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ],
        0xb8 => &[0xb8, 0x48, 0x00],
        0xbb => &[
            0xbb, 0x01, 0x00, 0x71, 0x08, 0x20, 0x00, 0x15, 0x05, 0x30, 0x00, 0x18, 0x03,
        ],
        0xbc => &[0xbc, 0x02, 0x00],
        0xc5 => &[0xc5, 0x03],
        0xe0 => &[0xe0, 0x00, 0x00, 0x00, 0x00],
        _ => return None,
    };
    let mut response = vec![0xa3, 0xf0];
    response.extend_from_slice(payload);
    Some(response)
}

fn virtual_f1_response(selector: Option<u8>) -> Option<Vec<u8>> {
    let payload: &[u8] = match selector? {
        0x00 => &[0x00, 0x01],
        0x01 => &[0x01, 0xdb, 0x00, 0x4b, 0x00],
        0xdb => &[
            0xdb, 0x01, 0x02, 0x00, 0xd1, 0x81, 0x0f, 0x00, 0xd3, 0x01, 0x16, 0x1e, 0x05, 0x15,
            0x00, 0x14, 0x1e, 0x62, 0x05, 0x00, 0x00, 0x01, 0x00, 0x10, 0x00, 0xd0, 0x02, 0x01,
            0x00, 0x14, 0x01, 0x00, 0x1e, 0x00, 0x02, 0x14, 0x02, 0x01, 0x0e, 0x02, 0x00, 0x07,
            0x00, 0xa1, 0x00, 0x00, 0x05, 0x00, 0xfe, 0x01, 0x11, 0x00, 0xd9, 0xf0, 0x3c, 0x00,
            0x00, 0x20, 0x2b, 0x00, 0x00, 0x44, 0xe3, 0x52, 0xff, 0xbd, 0x1e, 0xe4, 0x26, 0x05,
            0x00, 0x7f, 0x00, 0x00, 0x00, 0x00,
        ],
        _ => return None,
    };
    let mut response = vec![0xa3, 0xf1];
    response.extend_from_slice(payload);
    Some(response)
}

async fn handle_host_control(
    socket: SeqPacket,
    peer: String,
    source_rx: watch::Receiver<Option<PhysicalSender>>,
) {
    let mut buffer = [0_u8; 512];
    let mut virtual_state = VirtualControlState::default();
    loop {
        let length = match socket.recv(&mut buffer).await {
            Ok(0) => break,
            Ok(length) => length,
            Err(error) => {
                eprintln!("trackpad-hid peer={peer} channel=control error={error}");
                break;
            }
        };
        let packet = buffer[..length].to_vec();
        println!("trackpad-hid peer={peer} channel=control received={packet:02x?}");
        if let Some(response) = virtual_control_response(&packet, &mut virtual_state) {
            println!(
                "trackpad-hid peer={peer} channel=control policy=virtual response={response:02x?}"
            );
            if socket.send(&response).await.is_err() {
                break;
            }
            continue;
        }

        let source = source_rx.borrow().clone();
        let Some(source) = source else {
            let _ = socket.send(&[0x01]).await;
            continue;
        };
        let (response_tx, response_rx) = oneshot::channel();
        if source
            .send(PhysicalRequest {
                packet,
                response: response_tx,
            })
            .await
            .is_err()
        {
            let _ = socket.send(&[0x01]).await;
            continue;
        }
        match tokio::time::timeout(CONTROL_TIMEOUT + Duration::from_millis(250), response_rx).await
        {
            Ok(Ok(Ok(response))) => {
                println!("trackpad-hid peer={peer} channel=control response={response:02x?}");
                if socket.send(&response).await.is_err() {
                    break;
                }
            }
            Ok(Ok(Err(error))) => {
                eprintln!("trackpad-hid peer={peer} control-proxy error={error}");
                let _ = socket.send(&[0x01]).await;
            }
            Ok(Err(_)) | Err(_) => {
                let _ = socket.send(&[0x01]).await;
            }
        }
    }
    println!("trackpad-hid peer={peer} channel=control state=disconnected");
}

async fn handle_transport_interrupt(socket: SeqPacket, peer: String) {
    force_active_link(&socket, &peer, "host-interrupt");
    if socket.send(TRACKPAD_RELEASE_PACKET).await.is_err() {
        return;
    }
    let mut buffer = [0_u8; 512];
    loop {
        match socket.recv(&mut buffer).await {
            Ok(0) => return,
            Ok(length) => println!(
                "trackpad-hid peer={peer} channel=interrupt received={:02x?}",
                &buffer[..length]
            ),
            Err(_) => return,
        }
    }
}

async fn handle_routed_interrupt(
    socket: SeqPacket,
    peer: String,
    mut packets: mpsc::UnboundedReceiver<RoutedPacket>,
) {
    force_active_link(&socket, &peer, "host-interrupt");
    if let Err(error) = socket.send(TRACKPAD_RELEASE_PACKET).await {
        eprintln!("trackpad-hid peer={peer} channel=interrupt initialization_error={error}");
        return;
    }
    let mut buffer = [0_u8; 512];
    let mut received_count = 0_u64;
    let mut sent_count = 0_u64;
    let mut coalesced_count = 0_u64;
    let mut latency = ForwardLatencyStats::default();
    let mut coalescer = NativeReportCoalescer::default();
    let mut pending = None;
    let mut forward_tick = tokio::time::interval(TRACKPAD_FORWARD_INTERVAL);
    forward_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    forward_tick.tick().await;
    loop {
        tokio::select! {
            result = socket.recv(&mut buffer) => match result {
                Ok(0) => return,
                Ok(length) => println!(
                    "trackpad-hid peer={peer} channel=interrupt received={:02x?}",
                    &buffer[..length]
                ),
                Err(error) => {
                    eprintln!("trackpad-hid peer={peer} channel=interrupt error={error}");
                    return;
                }
            },
            _ = forward_tick.tick() => {
                if let Some(packet) = pending.take() {
                    if !send_routed_packet(
                        &socket,
                        &peer,
                        packet,
                        &mut sent_count,
                        &mut latency,
                    ).await {
                        return;
                    }
                }
            }
            packet = packets.recv() => match packet {
                Some(packet) => {
                    received_count += 1;
                    if coalescer.should_send_immediately(&packet.bytes) {
                        if pending.take().is_some() {
                            coalesced_count += 1;
                        }
                        if !send_routed_packet(
                            &socket,
                            &peer,
                            packet,
                            &mut sent_count,
                            &mut latency,
                        ).await {
                            return;
                        }
                    } else if pending.replace(packet).is_some() {
                        coalesced_count += 1;
                    }
                    if should_log_report_count(received_count) {
                        println!(
                            "trackpad-hid peer={peer} channel=interrupt reports_received={received_count} reports_sent={sent_count} reports_coalesced={coalesced_count} pending={}",
                            u8::from(pending.is_some()),
                        );
                    }
                }
                None => return,
            }
        }
    }
}

async fn send_routed_packet(
    socket: &SeqPacket,
    peer: &str,
    packet: RoutedPacket,
    sent_count: &mut u64,
    latency: &mut ForwardLatencyStats,
) -> bool {
    let send_started = Instant::now();
    let queue_delay = send_started.saturating_duration_since(packet.received_at);
    if let Err(error) = socket.send(&packet.bytes).await {
        eprintln!("trackpad-hid peer={peer} channel=interrupt send_error={error}");
        return false;
    }
    let send_delay = send_started.elapsed();
    let total_delay = packet.received_at.elapsed();
    *sent_count += 1;
    latency.record(queue_delay, send_delay, total_delay);
    if should_log_report_count(*sent_count) {
        println!(
            "trackpad-hid peer={peer} channel=interrupt reports_sent={sent_count} {}",
            latency.summary()
        );
        latency.clear();
    }
    true
}

#[derive(Default)]
struct NativeReportCoalescer {
    last_state: Option<Vec<u8>>,
}

impl NativeReportCoalescer {
    fn should_send_immediately(&mut self, packet: &[u8]) -> bool {
        let Some(state) = native_report_state(packet) else {
            return true;
        };
        if self.last_state.as_ref() == Some(&state) {
            return false;
        }
        self.last_state = Some(state);
        true
    }
}

fn native_report_state(packet: &[u8]) -> Option<Vec<u8>> {
    if packet.len() < 5 || packet[..2] != [0xa1, 0x31] || !(packet.len() - 5).is_multiple_of(9) {
        return None;
    }
    let touches = (packet.len() - 5) / 9;
    let mut state = Vec::with_capacity(2 + touches * 2);
    state.push(packet[2] & 0x01);
    state.push(touches as u8);
    for touch in packet[5..].chunks_exact(9) {
        state.push(touch[8] & 0x0f);
        state.push(touch[3] & 0xc0);
    }
    Some(state)
}

#[derive(Default)]
struct ForwardLatencyStats {
    queue_us: Vec<u64>,
    send_us: Vec<u64>,
    total_us: Vec<u64>,
}

impl ForwardLatencyStats {
    fn record(&mut self, queue: Duration, send: Duration, total: Duration) {
        self.queue_us.push(duration_us(queue));
        self.send_us.push(duration_us(send));
        self.total_us.push(duration_us(total));
    }

    fn summary(&mut self) -> String {
        format!(
            "latency_us queue_p95={} send_p95={} total_p50={} total_p95={} total_max={}",
            percentile(&mut self.queue_us, 95),
            percentile(&mut self.send_us, 95),
            percentile(&mut self.total_us, 50),
            percentile(&mut self.total_us, 95),
            self.total_us.iter().copied().max().unwrap_or_default(),
        )
    }

    fn clear(&mut self) {
        self.queue_us.clear();
        self.send_us.clear();
        self.total_us.clear();
    }
}

fn duration_us(duration: Duration) -> u64 {
    duration.as_micros().min(u128::from(u64::MAX)) as u64
}

fn percentile(values: &mut [u64], percentile: usize) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    values[(values.len() - 1) * percentile.min(100) / 100]
}

fn should_log_report_count(count: u64) -> bool {
    count == 1 || count.is_multiple_of(256)
}

fn force_active_link(socket: &SeqPacket, peer: &str, channel: &str) {
    match socket.as_ref().set_power_forced_active(true) {
        Ok(()) => println!(
            "trackpad-hid peer={peer} channel={channel} power=force-active state=configured"
        ),
        Err(error) => {
            eprintln!("trackpad-hid peer={peer} channel={channel} power=force-active error={error}")
        }
    }
}

fn dispatch_packet(
    peers: &mut BTreeMap<String, PeerChannel>,
    address: &str,
    packet: RoutedPacket,
    source: &str,
) {
    let Some(peer) = peers.get(address) else {
        eprintln!("trackpad-route destination={address} source={source} state=unavailable");
        return;
    };
    if peer.packets.send(packet).is_err() {
        peers.remove(address);
        eprintln!("trackpad-route destination={address} source={source} state=disconnected");
    }
}

fn set_device_class(adapter: &str) -> Result<()> {
    let status = Command::new("hciconfig")
        .args([adapter, "class", TRACKPAD_DEVICE_CLASS])
        .status()
        .wrap_err("failed to run hciconfig")?;
    if !status.success() {
        bail!("hciconfig failed to set {adapter} class to {TRACKPAD_DEVICE_CLASS}");
    }
    Ok(())
}

fn service_record(product: &str) -> String {
    let product = xml_escape(product);
    let descriptor = TRACKPAD_REPORT_DESCRIPTOR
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
  <attribute id="0x0101"><text value="Native Magic Trackpad proxy" /></attribute>
  <attribute id="0x0102"><text value="Apple Inc." /></attribute>
  <attribute id="0x0200"><uint16 value="0x0100" /></attribute>
  <attribute id="0x0201"><uint16 value="0x0111" /></attribute>
  <attribute id="0x0202"><uint8 value="0x80" /></attribute>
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
    fn trackpad_service_uses_only_the_native_descriptor() {
        let record = service_record("Nexdesk Trackpad");
        assert!(record.contains("0x0011"));
        assert!(record.contains("0x0013"));
        assert!(record.contains("05010902A1018502"));
        assert!(!record.contains("05010906A1018501"));
        assert!(record.contains("Nexdesk Trackpad"));
    }

    #[test]
    fn trackpad_pnp_identity_matches_a1535() {
        let record = pnp_service_record();
        assert!(record.contains("0x004C"));
        assert!(record.contains("0x0265"));
        assert!(record.contains("0x0318"));
    }

    #[test]
    fn virtualizes_host_writes_without_mutating_the_source() {
        let mut state = VirtualControlState::default();
        assert_eq!(
            virtual_control_response(&[0x71], &mut state),
            Some(vec![0x00])
        );
        assert_eq!(
            virtual_control_response(&[0x53, 0xc6, 0x01, 0x18, 0x02, 0x20], &mut state),
            Some(vec![0x00])
        );
        assert_eq!(
            virtual_control_response(&[0x53, 0xf2, 0x21, 0x01], &mut state),
            Some(vec![0x00])
        );
        assert_eq!(state.selector, None);
    }

    #[test]
    fn virtualizes_selector_based_apple_capability_reads() {
        let mut state = VirtualControlState::default();
        assert_eq!(
            virtual_control_response(&[0x53, 0xff, 0xbb], &mut state),
            Some(vec![0x00])
        );
        assert_eq!(
            virtual_control_response(&[0x43, 0xf0], &mut state),
            Some(vec![
                0xa3, 0xf0, 0xbb, 0x01, 0x00, 0x71, 0x08, 0x20, 0x00, 0x15, 0x05, 0x30, 0x00, 0x18,
                0x03,
            ])
        );
        virtual_control_response(&[0x53, 0xff, 0x01], &mut state);
        assert_eq!(
            virtual_control_response(&[0x43, 0xf1], &mut state),
            Some(vec![0xa3, 0xf1, 0x01, 0xdb, 0x00, 0x4b, 0x00])
        );
    }

    #[test]
    fn virtualizes_battery_reads_and_proxies_unknown_reads() {
        let mut state = VirtualControlState::default();
        assert_eq!(
            virtual_control_response(&[0x41, 0x90], &mut state),
            Some(vec![0xa1, 0x90, 0x00, 0x64])
        );
        assert_eq!(virtual_control_response(&[0x43, 0xaa], &mut state), None);
    }

    #[test]
    fn reads_trimmed_route_state() {
        let path = std::env::temp_dir().join(format!(
            "nexdesk-trackpad-route-test-{}",
            std::process::id()
        ));
        std::fs::write(&path, "right\n").unwrap();
        assert_eq!(read_route_state(&path).unwrap(), "right");
        std::fs::remove_file(path).unwrap();
    }

    fn native_packet(click: u8, touches: &[(u8, u8)], coordinate: u8) -> Vec<u8> {
        let mut packet = vec![0xa1, 0x31, click, 0x00, 0x00];
        for (id, state) in touches {
            let mut touch = [0_u8; 9];
            touch[0] = coordinate;
            touch[3] = *state;
            touch[8] = *id;
            packet.extend_from_slice(&touch);
        }
        packet
    }

    #[test]
    fn coalesces_only_stable_native_coordinate_frames() {
        let mut coalescer = NativeReportCoalescer::default();
        assert!(coalescer.should_send_immediately(&native_packet(0, &[(3, 0x80)], 1)));
        assert!(!coalescer.should_send_immediately(&native_packet(0, &[(3, 0x80)], 2)));
        assert!(coalescer.should_send_immediately(&native_packet(1, &[(3, 0x80)], 3)));
        assert!(coalescer.should_send_immediately(&native_packet(1, &[(3, 0x80), (4, 0x80)], 4,)));
        assert!(coalescer.should_send_immediately(TRACKPAD_RELEASE_PACKET));
    }

    #[test]
    fn never_coalesces_unknown_interrupt_reports() {
        let mut coalescer = NativeReportCoalescer::default();
        assert!(coalescer.should_send_immediately(&[0xa1, 0x90, 0x00, 0x64]));
        assert!(coalescer.should_send_immediately(&[0xa1, 0x31, 0x00]));
    }

    #[test]
    fn forwarding_latency_percentiles_are_deterministic() {
        let mut values = vec![100, 10, 50, 30, 20];
        assert_eq!(percentile(&mut values, 50), 30);
        assert_eq!(percentile(&mut values, 95), 50);
        assert_eq!(percentile(&mut [], 95), 0);
    }

    #[test]
    fn report_progress_logging_is_rate_limited() {
        assert!(should_log_report_count(1));
        assert!(!should_log_report_count(2));
        assert!(should_log_report_count(256));
        assert!(should_log_report_count(512));
    }

    #[test]
    fn rejects_duplicate_trackpad_destinations() {
        let destinations = vec![
            Destination {
                label: "left".to_owned(),
                address: "one".to_owned(),
            },
            Destination {
                label: "left".to_owned(),
                address: "two".to_owned(),
            },
        ];
        assert!(destination_map(&destinations).is_err());
    }
}

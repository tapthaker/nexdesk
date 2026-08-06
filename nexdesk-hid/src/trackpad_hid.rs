use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    process::Command,
    sync::Arc,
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
    session::{self, ChannelExit, ChannelLifecycle},
};

const PROFILE_REGISTRATION_UUID: Uuid = Uuid::from_u128(0x4e65_7864_6573_6b2d_5450_4144_5052_4f46);
const PNP_REGISTRATION_UUID: Uuid = Uuid::from_u128(0x4e65_7864_6573_6b2d_5450_4144_504e_5021);
const HID_CONTROL_PSM: u16 = 0x0011;
const HID_INTERRUPT_PSM: u16 = 0x0013;
const TRACKPAD_DEVICE_CLASS: &str = "0x002580";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
const ROUTE_POLL_INTERVAL: Duration = Duration::from_millis(20);
const HOST_ROLE_SETTLE_TIMEOUT: Duration = Duration::from_secs(1);
const HOST_ROLE_POLL_INTERVAL: Duration = Duration::from_millis(50);
const HOST_ROLE_REPAIR_DELAY: Duration = Duration::from_millis(250);
const PHYSICAL_INBOUND_GRACE: Duration = Duration::from_millis(250);
const PHYSICAL_RETRY_BACKOFF: Duration = Duration::from_secs(1);
const PHYSICAL_LINK_RECOVERY_ATTEMPTS: u8 = 2;
const PHYSICAL_LINK_DISCONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const PHYSICAL_LINK_CLEAR_TIMEOUT: Duration = Duration::from_secs(2);
const PHYSICAL_LINK_CLEAR_POLL_INTERVAL: Duration = Duration::from_millis(50);
const TRACKPAD_ADAPTER_RESET_DELAY: Duration = Duration::from_secs(1);
const INBOUND_CHANNEL_PAIR_TIMEOUT: Duration = Duration::from_secs(1);
const BACKLOG_EVIDENCE_HELPER: &str = "/usr/local/libexec/nexdesk-capture-backlog-evidence";
const BACKLOG_EVIDENCE_TIMEOUT: Duration = Duration::from_secs(10);
const HOST_RECOVERY_HELPER: &str = "/usr/local/libexec/nexdesk-recover-inactive-host";
const HOST_RECOVERY_TIMEOUT: Duration = Duration::from_secs(10);
const COMPLETION_MONITOR_START_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_NATIVE_REPORTS_IN_FLIGHT: usize = 5;
const FLOW_LOG_INTERVAL: u64 = 256;
const HID_NOT_READY_RESPONSE: [u8; 1] = [0x01];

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
    let link_faults = crate::hci_monitor::start(&adapter_name).link_faults;
    let acl_completion_monitor = routing.as_ref().map(|routing| {
        crate::hci_latency::start(
            &adapter_name,
            routing
                .destinations
                .iter()
                .map(|destination| destination.address.clone())
                .collect(),
        )
    });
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
        serve_routing_loop(
            &control,
            &interrupt,
            &adapter,
            &adapter_name,
            address,
            routing,
            RoutingMonitors {
                link_faults,
                acl_completion: acl_completion_monitor
                    .expect("routed Trackpad requires ACL completion telemetry"),
            },
        )
        .await?;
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
                let session_id = session::next_session_id();
                println!("trackpad-hid peer={} session={session_id} channel=control direction=inbound state=connected", peer.addr);
                tokio::spawn(handle_host_control(socket, peer.addr.to_string(), source_rx.clone(), session_id, "inbound"));
            }
            result = interrupt.accept() => {
                let (socket, peer) = result.wrap_err("failed to accept a trackpad interrupt connection")?;
                let session_id = session::next_session_id();
                println!("trackpad-hid peer={} session={session_id} channel=interrupt direction=inbound state=connected", peer.addr);
                tokio::spawn(handle_transport_interrupt(socket, peer.addr.to_string(), session_id, "inbound"));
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
    measure_completion: bool,
}

impl RoutedPacket {
    fn source(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            received_at: Instant::now(),
            measure_completion: true,
        }
    }

    fn synthetic(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            received_at: Instant::now(),
            measure_completion: false,
        }
    }

    fn is_native(&self) -> bool {
        self.bytes.starts_with(&[0xa1, 0x31])
    }

    fn is_contact_release(&self) -> bool {
        self.is_native() && self.bytes.len() == TRACKPAD_RELEASE_PACKET.len()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ReportFlowMetrics {
    in_flight: usize,
    has_pending_release: bool,
    has_latest: bool,
    deferred: u64,
    superseded: u64,
}

enum ReportFlowAction {
    Send(RoutedPacket),
    Hold {
        metrics: ReportFlowMetrics,
        should_log: bool,
    },
}

struct CompletionFlowAction {
    packet: Option<RoutedPacket>,
    resumed: bool,
    metrics: ReportFlowMetrics,
}

struct NativeReportFlow {
    maximum_in_flight: usize,
    in_flight: usize,
    pending_release: Option<RoutedPacket>,
    latest: Option<RoutedPacket>,
    deferred: u64,
    superseded: u64,
    congested: bool,
}

impl NativeReportFlow {
    fn new(maximum_in_flight: usize) -> Self {
        assert!(maximum_in_flight > 0);
        Self {
            maximum_in_flight,
            in_flight: 0,
            pending_release: None,
            latest: None,
            deferred: 0,
            superseded: 0,
            congested: false,
        }
    }

    fn offer(&mut self, packet: RoutedPacket) -> ReportFlowAction {
        if self.in_flight < self.maximum_in_flight {
            self.in_flight += 1;
            return ReportFlowAction::Send(packet);
        }

        self.deferred += 1;
        self.congested = true;
        if packet.is_contact_release() {
            self.superseded += u64::from(self.pending_release.take().is_some());
            self.superseded += u64::from(self.latest.take().is_some());
            self.pending_release = Some(packet);
        } else {
            self.superseded += u64::from(self.latest.replace(packet).is_some());
        }
        ReportFlowAction::Hold {
            metrics: self.metrics(),
            should_log: self.deferred == 1 || self.deferred.is_multiple_of(FLOW_LOG_INTERVAL),
        }
    }

    fn complete(&mut self) -> CompletionFlowAction {
        self.in_flight = self.in_flight.saturating_sub(1);
        let packet = self.pending_release.take().or_else(|| self.latest.take());
        if packet.is_some() {
            self.in_flight += 1;
        }
        let resumed = self.congested && packet.is_none();
        if resumed {
            self.congested = false;
        }
        CompletionFlowAction {
            packet,
            resumed,
            metrics: self.metrics(),
        }
    }

    fn clear_pending(&mut self) {
        self.pending_release = None;
        self.latest = None;
        self.congested = false;
    }

    fn reset(&mut self) {
        self.in_flight = 0;
        self.pending_release = None;
        self.latest = None;
        self.congested = false;
    }

    fn metrics(&self) -> ReportFlowMetrics {
        ReportFlowMetrics {
            in_flight: self.in_flight,
            has_pending_release: self.pending_release.is_some(),
            has_latest: self.latest.is_some(),
            deferred: self.deferred,
            superseded: self.superseded,
        }
    }
}

impl Default for NativeReportFlow {
    fn default() -> Self {
        Self::new(MAX_NATIVE_REPORTS_IN_FLIGHT)
    }
}

#[derive(Debug)]
enum SourceEvent {
    Packet(RoutedPacket),
    Disconnected,
    AdapterResetRequired(crate::hci_monitor::LinkFault),
}

enum InboundSourceChannel {
    Control(SeqPacket),
    Interrupt(SeqPacket),
}

enum InboundSourceResult {
    Connected(SeqPacket, SeqPacket),
    PairTimedOut,
    ListenerClosed,
}

enum ConnectionRace<I, O> {
    Inbound(I),
    Outbound(O),
}

struct PendingInboundSource<'a> {
    peer: &'a str,
    control: Option<SeqPacket>,
    interrupt: Option<SeqPacket>,
}

impl<'a> PendingInboundSource<'a> {
    fn new(peer: &'a str) -> Self {
        Self {
            peer,
            control: None,
            interrupt: None,
        }
    }

    fn accept(&mut self, channel: InboundSourceChannel) {
        match channel {
            InboundSourceChannel::Control(socket) => {
                if self.control.replace(socket).is_some() {
                    log_unpaired_source_channel(self.peer, "control", "replaced-before-pair");
                }
            }
            InboundSourceChannel::Interrupt(socket) => {
                if self.interrupt.replace(socket).is_some() {
                    log_unpaired_source_channel(self.peer, "interrupt", "replaced-before-pair");
                }
            }
        }
    }

    fn complete(&mut self) -> Option<(SeqPacket, SeqPacket)> {
        if self.control.is_some() && self.interrupt.is_some() {
            Some((self.control.take().unwrap(), self.interrupt.take().unwrap()))
        } else {
            None
        }
    }

    fn discard(&mut self, cause: &str) {
        if self.control.take().is_some() {
            log_unpaired_source_channel(self.peer, "control", cause);
        }
        if self.interrupt.take().is_some() {
            log_unpaired_source_channel(self.peer, "interrupt", cause);
        }
    }
}

impl Drop for PendingInboundSource<'_> {
    fn drop(&mut self) {
        self.discard("connection-race-cancelled");
    }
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

#[derive(Debug)]
enum HostRecoveryOutcome {
    Complete(String),
    Deferred(String),
}

#[derive(Debug)]
enum BacklogRecoveryEvent {
    EvidenceVerified {
        peer: String,
    },
    Finished {
        peer: String,
        result: std::result::Result<HostRecoveryOutcome, String>,
    },
}

struct OutboundHostOptions {
    adapter: bluer::Adapter,
    adapter_name: String,
    local_address: Address,
    remote_address: Address,
    peer_events: mpsc::UnboundedSender<PeerEvent>,
    source_rx: watch::Receiver<Option<PhysicalSender>>,
    forwarded_reports: crate::hci_latency::ForwardedReportRegistration,
    connection_gate: Arc<tokio::sync::Mutex<()>>,
}

struct RoutingMonitors {
    link_faults: mpsc::UnboundedReceiver<crate::hci_monitor::LinkFault>,
    acl_completion: crate::hci_latency::CompletionMonitor,
}

struct PhysicalTrackpadOptions {
    adapter_name: String,
    device: bluer::Device,
    local_address: Address,
    trackpad_address: Address,
    events: mpsc::UnboundedSender<SourceEvent>,
    source_tx: watch::Sender<Option<PhysicalSender>>,
    inbound: mpsc::UnboundedReceiver<InboundSourceChannel>,
    connection_gate: Arc<tokio::sync::Mutex<()>>,
    link_faults: mpsc::UnboundedReceiver<crate::hci_monitor::LinkFault>,
}

struct PhysicalConnectionOptions<'a> {
    events: &'a mpsc::UnboundedSender<SourceEvent>,
    peer: &'a str,
    source_handle: Option<u16>,
    link_faults: &'a mut mpsc::UnboundedReceiver<crate::hci_monitor::LinkFault>,
    session_id: u64,
    direction: &'static str,
}

async fn serve_routing_loop(
    control: &SeqPacketListener,
    interrupt: &SeqPacketListener,
    adapter: &bluer::Adapter,
    adapter_name: &str,
    local_address: Address,
    options: RoutingOptions,
    monitors: RoutingMonitors,
) -> Result<()> {
    let RoutingMonitors {
        link_faults,
        acl_completion,
    } = monitors;
    let crate::hci_latency::CompletionMonitor {
        samples: mut acl_completion_rx,
        forwarded_reports,
        generation: mut completion_monitor_generation_rx,
    } = acl_completion;
    let initial_monitor_generation = *completion_monitor_generation_rx.borrow_and_update();
    let mut completion_monitor_generation_open = true;
    let mut report_flow_enabled = initial_monitor_generation == 1;
    if initial_monitor_generation == 0 {
        match tokio::time::timeout(
            COMPLETION_MONITOR_START_TIMEOUT,
            completion_monitor_generation_rx.changed(),
        )
        .await
        {
            Ok(Ok(())) => {
                let generation = *completion_monitor_generation_rx.borrow_and_update();
                report_flow_enabled = generation == 1;
            }
            Ok(Err(_)) => completion_monitor_generation_open = false,
            Err(_) => completion_monitor_generation_open = false,
        }
    }
    if !report_flow_enabled {
        crate::diagnostics::error(
            "trackpad-flow state=disabled action=native-passthrough cause=completion-monitor-startup-unavailable"
        );
    }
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
    let trackpad_device = adapter
        .device(trackpad_address)
        .wrap_err("failed to access the physical trackpad BlueZ device")?;
    let (source_event_tx, mut source_event_rx) = mpsc::unbounded_channel();
    let (source_tx, source_rx) = watch::channel::<Option<PhysicalSender>>(None);
    let (inbound_source_tx, inbound_source_rx) = mpsc::unbounded_channel();

    let (peer_event_tx, mut peer_event_rx) = mpsc::unbounded_channel();
    let (backlog_recovery_tx, mut backlog_recovery_rx) = mpsc::unbounded_channel();
    let mut pending_recoveries = BTreeSet::new();
    let mut recoveries_in_progress = BTreeSet::new();
    let mut report_flows = destinations
        .values()
        .map(|peer| (peer.clone(), NativeReportFlow::default()))
        .collect::<BTreeMap<_, _>>();
    for remote_address in remote_addresses {
        tokio::spawn(maintain_outbound_host(OutboundHostOptions {
            adapter: adapter.clone(),
            adapter_name: adapter_name.to_owned(),
            local_address,
            remote_address,
            peer_events: peer_event_tx.clone(),
            source_rx: source_rx.clone(),
            forwarded_reports: forwarded_reports.clone(),
            connection_gate: connection_gate.clone(),
        }));
    }
    tokio::spawn(maintain_physical_trackpad(PhysicalTrackpadOptions {
        adapter_name: adapter_name.to_owned(),
        device: trackpad_device,
        local_address,
        trackpad_address,
        events: source_event_tx,
        source_tx,
        inbound: inbound_source_rx,
        connection_gate: connection_gate.clone(),
        link_faults,
    }));

    let mut peers = BTreeMap::new();
    let mut acl_completion_monitor_open = true;
    let backlog_clock = Instant::now();
    let mut backlog_detector = crate::backlog::Detector::new(Duration::ZERO);
    let mut route_poll = tokio::time::interval(ROUTE_POLL_INTERVAL);
    route_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            result = control.accept() => {
                let (socket, peer) = result.wrap_err("failed to accept a trackpad control connection")?;
                if peer.addr == trackpad_address {
                    println!("trackpad-source peer={} session=pending channel=control direction=inbound state=accepted", peer.addr);
                    if inbound_source_tx.send(InboundSourceChannel::Control(socket)).is_err() {
                        log_unpaired_source_channel(&peer.addr.to_string(), "control", "source-manager-stopped");
                    }
                } else {
                    let session_id = session::next_session_id();
                    println!("trackpad-hid peer={} session={session_id} channel=control direction=inbound state=connected", peer.addr);
                    tokio::spawn(handle_host_control(socket, peer.addr.to_string(), source_rx.clone(), session_id, "inbound"));
                }
            }
            result = interrupt.accept() => {
                let (socket, peer) = result.wrap_err("failed to accept a trackpad interrupt connection")?;
                if peer.addr == trackpad_address {
                    println!("trackpad-source peer={} session=pending channel=interrupt direction=inbound state=accepted", peer.addr);
                    if inbound_source_tx.send(InboundSourceChannel::Interrupt(socket)).is_err() {
                        log_unpaired_source_channel(&peer.addr.to_string(), "interrupt", "source-manager-stopped");
                    }
                } else {
                    let peer = peer.addr.to_string();
                    let id = session::next_session_id();
                    println!("trackpad-hid peer={peer} session={id} channel=interrupt direction=inbound state=connected");
                    let (packet_tx, packet_rx) = mpsc::unbounded_channel();
                    if peers
                        .insert(peer.clone(), PeerChannel { id, packets: packet_tx })
                        .is_none()
                    {
                        report_flows.entry(peer.clone()).or_default().reset();
                    }
                    let disconnected_tx = peer_event_tx.clone();
                    let registrations = forwarded_reports.clone();
                    tokio::spawn(async move {
                        handle_routed_interrupt(
                            socket,
                            peer.clone(),
                            packet_rx,
                            registrations,
                            id,
                            "inbound",
                        )
                        .await;
                        let _ = disconnected_tx.send(PeerEvent::Disconnected { address: peer, id });
                    });
                }
            }
            event = peer_event_rx.recv() => match event {
                Some(PeerEvent::Connected { address, id, packets }) => {
                    if peers
                        .insert(address.clone(), PeerChannel { id, packets })
                        .is_none()
                    {
                        report_flows.entry(address).or_default().reset();
                    }
                }
                Some(PeerEvent::Disconnected { address, id }) => {
                    if peers.get(&address).is_some_and(|peer| peer.id == id) {
                        peers.remove(&address);
                        report_flows.entry(address).or_default().reset();
                    }
                }
                None => bail!("trackpad host connection manager stopped unexpectedly"),
            },
            event = source_event_rx.recv() => match event {
                Some(SourceEvent::Packet(packet)) => {
                    if let Some(address) = destinations.get(&selected) {
                        dispatch_source_packet(
                            &mut peers,
                            &mut report_flows,
                            address,
                            packet,
                            report_flow_enabled,
                        );
                    }
                }
                Some(SourceEvent::Disconnected) => {
                    if let Some(address) = destinations.get(&selected) {
                        report_flows.entry(address.clone()).or_default().clear_pending();
                        dispatch_packet(
                            &mut peers,
                            address,
                            RoutedPacket::synthetic(TRACKPAD_RELEASE_PACKET.to_vec()),
                            "physical-disconnect",
                        );
                    }
                }
                Some(SourceEvent::AdapterResetRequired(fault)) => {
                    power_cycle_trackpad_adapter(adapter, adapter_name, &fault).await?;
                    bail!(
                        "restarting after resetting {adapter_name} for physical trackpad link fault {} status 0x{:02x}",
                        fault.event,
                        fault.status
                    );
                }
                None => bail!("physical trackpad connection manager stopped unexpectedly"),
            },
            generation = completion_monitor_generation_rx.changed(), if completion_monitor_generation_open => {
                match generation {
                    Ok(()) => {
                        let completion_monitor_generation =
                            *completion_monitor_generation_rx.borrow_and_update();
                        for flow in report_flows.values_mut() {
                            flow.reset();
                        }
                        backlog_detector = crate::backlog::Detector::new(backlog_clock.elapsed());
                        if completion_monitor_generation > 1 {
                            report_flow_enabled = false;
                            crate::diagnostics::error(format!(
                                "trackpad-flow state=disabled action=native-passthrough cause=completion-monitor-restarted generation={completion_monitor_generation}"
                            ));
                            if let Some(address) = destinations.get(&selected) {
                                dispatch_packet(
                                    &mut peers,
                                    address,
                                    RoutedPacket::synthetic(TRACKPAD_RELEASE_PACKET.to_vec()),
                                    "completion-monitor-reset",
                                );
                            }
                        }
                    }
                    Err(_) => {
                        completion_monitor_generation_open = false;
                        report_flow_enabled = false;
                        for flow in report_flows.values_mut() {
                            flow.reset();
                        }
                        crate::diagnostics::error(
                            "trackpad-flow state=disabled action=native-passthrough cause=completion-monitor-stopped"
                        );
                    }
                }
            }
            sample = acl_completion_rx.recv(), if acl_completion_monitor_open => {
                match sample {
                    Some(sample) => {
                        complete_source_packet(
                            &mut peers,
                            &mut report_flows,
                            &sample.peer,
                        );
                        if let Some(selected_peer) = destinations.get(&selected) {
                            if let Some(assessment) = backlog_detector.observe(
                                &sample,
                                selected_peer,
                                backlog_clock.elapsed(),
                            ) {
                                handle_backlog_assessment(assessment, &backlog_recovery_tx);
                            }
                        }
                    }
                    None => {
                        acl_completion_monitor_open = false;
                        report_flow_enabled = false;
                        for flow in report_flows.values_mut() {
                            flow.reset();
                        }
                        crate::diagnostics::error(
                            "bluetooth-acl-monitor state=stopped cause=sample-channel-closed action=native-passthrough"
                        );
                    }
                }
            }
            recovery = backlog_recovery_rx.recv() => {
                match recovery {
                    Some(BacklogRecoveryEvent::EvidenceVerified { peer }) => {
                        if destinations.values().any(|configured| configured == &peer) {
                            pending_recoveries.insert(peer.clone());
                            crate::diagnostics::event(format!(
                                "trackpad-backlog peer={peer} state=recovery-pending action=wait-for-route-away scope=keyboard,trackpad"
                            ));
                            let selected_peer = destinations
                                .get(&selected)
                                .expect("selected destination must remain configured");
                            start_pending_host_recoveries(
                                &mut pending_recoveries,
                                &mut recoveries_in_progress,
                                selected_peer,
                                &selected,
                                &backlog_recovery_tx,
                            );
                        } else {
                            crate::diagnostics::error(format!(
                                "trackpad-backlog peer={peer} state=recovery-deferred cause=unknown-destination"
                            ));
                        }
                    }
                    Some(BacklogRecoveryEvent::Finished { peer, result }) => {
                        recoveries_in_progress.remove(&peer);
                        pending_recoveries.remove(&peer);
                        match result {
                            Ok(HostRecoveryOutcome::Complete(summary)) => {
                                crate::diagnostics::event(format!(
                                    "trackpad-backlog peer={peer} state=recovery-complete {summary}"
                                ));
                            }
                            Ok(HostRecoveryOutcome::Deferred(summary)) => {
                                pending_recoveries.insert(peer.clone());
                                crate::diagnostics::event(format!(
                                    "trackpad-backlog peer={peer} state=recovery-pending action=wait-for-route-away cause=route-changed {summary}"
                                ));
                            }
                            Err(error) => crate::diagnostics::error(format!(
                                "trackpad-backlog peer={peer} state=recovery-failed action=none error={error}"
                            )),
                        }
                    }
                    None => bail!("trackpad backlog recovery coordinator stopped unexpectedly"),
                }
            }
            _ = route_poll.tick() => {
                match read_route_state(&options.route_state) {
                    Ok(label) if label != selected && destinations.contains_key(&label) => {
                        if let Some(address) = destinations.get(&selected) {
                            report_flows.entry(address.clone()).or_default().clear_pending();
                            dispatch_packet(
                                &mut peers,
                                address,
                                RoutedPacket::synthetic(TRACKPAD_RELEASE_PACKET.to_vec()),
                                "handoff-release",
                            );
                        }
                        selected = label;
                        if let Some(address) = destinations.get(&selected) {
                            report_flows.entry(address.clone()).or_default().clear_pending();
                            dispatch_packet(
                                &mut peers,
                                address,
                                RoutedPacket::synthetic(TRACKPAD_RELEASE_PACKET.to_vec()),
                                "handoff-initialize",
                            );
                        }
                        println!("trackpad-route selected={selected} source=route-state state=switched");
                        let selected_peer = destinations
                            .get(&selected)
                            .expect("selected destination must remain configured");
                        start_pending_host_recoveries(
                            &mut pending_recoveries,
                            &mut recoveries_in_progress,
                            selected_peer,
                            &selected,
                            &backlog_recovery_tx,
                        );
                    }
                    Ok(_) => {}
                    Err(error) => crate::diagnostics::error(format!(
                        "trackpad-route route-state state=error error={error:#}"
                    )),
                }
            }
            result = tokio::signal::ctrl_c() => {
                result.wrap_err("failed to listen for shutdown")?;
                return Ok(());
            }
        }
    }
}

fn handle_backlog_assessment(
    assessment: crate::backlog::Assessment,
    recovery_events: &mpsc::UnboundedSender<BacklogRecoveryEvent>,
) {
    match assessment {
        crate::backlog::Assessment::Suspected(metrics) => {
            log_backlog_metrics("suspected", "continue-observation", &metrics, false);
        }
        crate::backlog::Assessment::Cleared(metrics) => {
            log_backlog_metrics("cleared", "none", &metrics, false);
        }
        crate::backlog::Assessment::Detected(metrics) => {
            log_backlog_metrics("detected", "capture-evidence", &metrics, true);
            tokio::spawn(prepare_backlog_incident(metrics, recovery_events.clone()));
        }
    }
}

fn log_backlog_metrics(
    state: &str,
    action: &str,
    metrics: &crate::backlog::WindowMetrics,
    error: bool,
) {
    let message = format!(
        "trackpad-backlog peer={} state={state} action={action} samples={} consecutive_severe_windows={} latency_us p50={} p95={} p99={} max={}",
        metrics.peer,
        metrics.samples,
        metrics.consecutive_severe_windows,
        duration_us(metrics.p50),
        duration_us(metrics.p95),
        duration_us(metrics.p99),
        duration_us(metrics.maximum),
    );
    if error {
        crate::diagnostics::error(message);
    } else {
        crate::diagnostics::event(message);
    }
}

async fn prepare_backlog_incident(
    metrics: crate::backlog::WindowMetrics,
    recovery_events: mpsc::UnboundedSender<BacklogRecoveryEvent>,
) {
    match capture_backlog_evidence(&metrics).await {
        Ok(evidence) => {
            crate::diagnostics::event(format!(
                "trackpad-backlog peer={} state=evidence-verified {evidence}",
                metrics.peer
            ));
            if recovery_events
                .send(BacklogRecoveryEvent::EvidenceVerified {
                    peer: metrics.peer.clone(),
                })
                .is_err()
            {
                crate::diagnostics::error(format!(
                    "trackpad-backlog peer={} state=recovery-deferred cause=coordinator-unavailable",
                    metrics.peer
                ));
            }
        }
        Err(error) => crate::diagnostics::error(format!(
            "trackpad-backlog peer={} state=recovery-deferred cause=evidence-capture-failed error={error:#}",
            metrics.peer
        )),
    }
}

async fn capture_backlog_evidence(metrics: &crate::backlog::WindowMetrics) -> Result<String> {
    let mut command = tokio::process::Command::new(BACKLOG_EVIDENCE_HELPER);
    command
        .args(backlog_evidence_args(metrics))
        .kill_on_drop(true);
    let output = tokio::time::timeout(BACKLOG_EVIDENCE_TIMEOUT, command.output())
        .await
        .wrap_err("timed out capturing Trackpad backlog evidence")?
        .wrap_err("failed to execute Trackpad backlog evidence helper")?;
    if !output.status.success() {
        bail!(
            "Trackpad backlog evidence helper exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let output = String::from_utf8(output.stdout)
        .wrap_err("Trackpad backlog evidence helper returned non-UTF-8 output")?;
    let output = output.trim();
    if !output.starts_with("backlog-evidence state=verified ") {
        bail!("Trackpad backlog evidence helper did not verify its bundle: {output:?}");
    }
    Ok(output.to_owned())
}

fn backlog_evidence_args(metrics: &crate::backlog::WindowMetrics) -> [String; 7] {
    [
        metrics.peer.clone(),
        metrics.samples.to_string(),
        duration_us(metrics.p50).to_string(),
        duration_us(metrics.p95).to_string(),
        duration_us(metrics.p99).to_string(),
        duration_us(metrics.maximum).to_string(),
        metrics.consecutive_severe_windows.to_string(),
    ]
}

fn take_inactive_recoveries(
    pending: &mut BTreeSet<String>,
    in_progress: &BTreeSet<String>,
    selected_peer: &str,
) -> Vec<String> {
    let ready = pending
        .iter()
        .filter(|peer| peer.as_str() != selected_peer && !in_progress.contains(*peer))
        .cloned()
        .collect::<Vec<_>>();
    for peer in &ready {
        pending.remove(peer);
    }
    ready
}

fn start_pending_host_recoveries(
    pending: &mut BTreeSet<String>,
    in_progress: &mut BTreeSet<String>,
    selected_peer: &str,
    selected_label: &str,
    recovery_events: &mpsc::UnboundedSender<BacklogRecoveryEvent>,
) {
    for peer in take_inactive_recoveries(pending, in_progress, selected_peer) {
        in_progress.insert(peer.clone());
        crate::diagnostics::event(format!(
            "trackpad-backlog peer={peer} state=recovery-started action=disconnect-inactive-host-links scope=keyboard,trackpad"
        ));
        let events = recovery_events.clone();
        let expected_route = selected_label.to_owned();
        tokio::spawn(async move {
            let result = recover_inactive_host(&peer, &expected_route)
                .await
                .map_err(|error| format!("{error:#}"));
            let _ = events.send(BacklogRecoveryEvent::Finished { peer, result });
        });
    }
}

async fn recover_inactive_host(peer: &str, expected_route: &str) -> Result<HostRecoveryOutcome> {
    let mut command = tokio::process::Command::new(HOST_RECOVERY_HELPER);
    command.args([peer, expected_route]).kill_on_drop(true);
    let output = tokio::time::timeout(HOST_RECOVERY_TIMEOUT, command.output())
        .await
        .wrap_err("timed out recovering inactive host links")?
        .wrap_err("failed to execute inactive host recovery helper")?;
    if !output.status.success() {
        bail!(
            "inactive host recovery helper exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let output = String::from_utf8(output.stdout)
        .wrap_err("inactive host recovery helper returned non-UTF-8 output")?;
    parse_host_recovery_output(output.trim())
}

fn parse_host_recovery_output(output: &str) -> Result<HostRecoveryOutcome> {
    if output.starts_with("host-recovery state=deferred ") {
        return Ok(HostRecoveryOutcome::Deferred(output.to_owned()));
    }
    if output.starts_with("host-recovery state=") {
        return Ok(HostRecoveryOutcome::Complete(output.to_owned()));
    }
    bail!("inactive host recovery helper returned unexpected output: {output:?}")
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

async fn maintain_physical_trackpad(options: PhysicalTrackpadOptions) {
    let PhysicalTrackpadOptions {
        adapter_name,
        device,
        local_address,
        trackpad_address,
        events,
        source_tx,
        mut inbound,
        connection_gate,
        mut link_faults,
    } = options;
    let peer = trackpad_address.to_string();
    let mut queued_inbound = None;
    loop {
        let connection = match queued_inbound.take() {
            Some((control, interrupt)) => Ok((control, interrupt, "inbound")),
            None => {
                race_physical_connections(
                    local_address,
                    trackpad_address,
                    &mut inbound,
                    connection_gate.clone(),
                    &peer,
                )
                .await
            }
        };
        let mut recovery_fault = None;
        match connection {
            Ok((control, interrupt, direction)) => {
                let session_id = session::next_session_id();
                println!("trackpad-source peer={peer} session={session_id} channels=control,interrupt direction={direction} state=connected");
                match enable_multitouch(&control).await {
                    Ok(()) => {
                        let source_handle = physical_source_handle(&adapter_name, &peer);
                        let (request_tx, request_rx) = mpsc::channel(16);
                        source_tx.send_replace(Some(request_tx));
                        println!("trackpad-source peer={peer} session={session_id} mode=native-multitouch state=connected");
                        recovery_fault = run_physical_connection(
                            control,
                            interrupt,
                            request_rx,
                            PhysicalConnectionOptions {
                                events: &events,
                                peer: &peer,
                                source_handle,
                                link_faults: &mut link_faults,
                                session_id,
                                direction,
                            },
                        )
                        .await;
                    }
                    Err(error) => {
                        crate::diagnostics::error(format!(
                            "trackpad-source peer={peer} session={session_id} channels=control,interrupt direction={direction} state=disconnected cause=initialization-failed duration_ms=0 error={error:#?}"
                        ));
                    }
                }
            }
            Err(error) => {
                crate::diagnostics::error(format!(
                    "trackpad-source peer={peer} state=retry error={error:#}"
                ));
            }
        }
        source_tx.send_replace(None);
        if events.send(SourceEvent::Disconnected).is_err() {
            return;
        }
        if let Some(fault) = recovery_fault {
            if !recover_physical_link(&adapter_name, &device, &peer, &fault).await {
                let _ = events.send(SourceEvent::AdapterResetRequired(fault));
                return;
            }
        }
        queued_inbound = receive_inbound_during_retry(&mut inbound, &peer).await;
    }
}

async fn receive_inbound_during_retry(
    inbound: &mut mpsc::UnboundedReceiver<InboundSourceChannel>,
    peer: &str,
) -> Option<(SeqPacket, SeqPacket)> {
    let retry = tokio::time::sleep(PHYSICAL_RETRY_BACKOFF);
    tokio::pin!(retry);
    loop {
        match race_inbound_first(receive_inbound_source(inbound, peer), retry.as_mut()).await {
            ConnectionRace::Inbound(InboundSourceResult::Connected(control, interrupt)) => {
                println!(
                    "trackpad-source peer={peer} connection-race winner=inbound loser=retry-backoff-cancelled"
                );
                return Some((control, interrupt));
            }
            ConnectionRace::Inbound(InboundSourceResult::PairTimedOut) => continue,
            ConnectionRace::Inbound(InboundSourceResult::ListenerClosed) => {
                retry.as_mut().await;
                return None;
            }
            ConnectionRace::Outbound(()) => return None,
        }
    }
}

async fn race_physical_connections(
    local_address: Address,
    trackpad_address: Address,
    inbound: &mut mpsc::UnboundedReceiver<InboundSourceChannel>,
    connection_gate: Arc<tokio::sync::Mutex<()>>,
    peer: &str,
) -> Result<(SeqPacket, SeqPacket, &'static str)> {
    let outbound = async move {
        tokio::time::sleep(PHYSICAL_INBOUND_GRACE).await;
        let _guard = connection_gate.lock().await;
        connect_hid_peer(local_address, trackpad_address, Some(SecurityLevel::Medium)).await
    };
    tokio::pin!(outbound);

    loop {
        match race_inbound_first(receive_inbound_source(inbound, peer), outbound.as_mut()).await {
            ConnectionRace::Inbound(InboundSourceResult::Connected(control, interrupt)) => {
                println!(
                    "trackpad-source peer={peer} connection-race winner=inbound loser=outbound-cancelled"
                );
                return Ok((control, interrupt, "inbound"));
            }
            ConnectionRace::Inbound(InboundSourceResult::PairTimedOut) => continue,
            ConnectionRace::Inbound(InboundSourceResult::ListenerClosed) => {
                return outbound
                    .as_mut()
                    .await
                    .map(|(control, interrupt)| (control, interrupt, "outbound"));
            }
            ConnectionRace::Outbound(result) => {
                if result.is_ok() {
                    println!(
                        "trackpad-source peer={peer} connection-race winner=outbound loser=inbound-cancelled"
                    );
                }
                return result.map(|(control, interrupt)| (control, interrupt, "outbound"));
            }
        }
    }
}

async fn race_inbound_first<I, O, Inbound, Outbound>(
    inbound: Inbound,
    mut outbound: Pin<&mut Outbound>,
) -> ConnectionRace<I, O>
where
    Inbound: Future<Output = I>,
    Outbound: Future<Output = O>,
{
    tokio::select! {
        biased;
        result = inbound => ConnectionRace::Inbound(result),
        result = &mut outbound => ConnectionRace::Outbound(result),
    }
}

async fn receive_inbound_source(
    inbound: &mut mpsc::UnboundedReceiver<InboundSourceChannel>,
    peer: &str,
) -> InboundSourceResult {
    let mut pending = PendingInboundSource::new(peer);
    let first = match inbound.recv().await {
        Some(channel) => channel,
        None => return InboundSourceResult::ListenerClosed,
    };
    pending.accept(first);
    if let Some((control, interrupt)) = pending.complete() {
        return InboundSourceResult::Connected(control, interrupt);
    }

    let deadline = tokio::time::sleep(INBOUND_CHANNEL_PAIR_TIMEOUT);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            channel = inbound.recv() => match channel {
                Some(channel) => pending.accept(channel),
                None => {
                    pending.discard("source-listener-stopped");
                    return InboundSourceResult::ListenerClosed;
                }
            },
            _ = &mut deadline => {
                pending.discard("channel-pair-timeout");
                return InboundSourceResult::PairTimedOut;
            },
        }
        if let Some((control, interrupt)) = pending.complete() {
            return InboundSourceResult::Connected(control, interrupt);
        }
    }
}

fn log_unpaired_source_channel(peer: &str, channel: &str, cause: &str) {
    crate::diagnostics::event(format!(
        "trackpad-source peer={peer} session=pending channel={channel} direction=inbound state=disconnected cause={cause}"
    ));
}

async fn run_physical_connection(
    control: SeqPacket,
    interrupt: SeqPacket,
    requests: mpsc::Receiver<PhysicalRequest>,
    options: PhysicalConnectionOptions<'_>,
) -> Option<crate::hci_monitor::LinkFault> {
    let PhysicalConnectionOptions {
        events,
        peer,
        source_handle,
        link_faults,
        session_id,
        direction,
    } = options;
    let started = Instant::now();
    let mut lifecycle =
        ChannelLifecycle::new("trackpad-source", peer, session_id, "interrupt", direction);
    force_active_link(&interrupt, peer, "source-interrupt");
    let mut interrupt_buffer = [0_u8; 512];
    let mut report_count = 0_u64;
    let mut observed_report_ids = BTreeSet::new();
    let mut link_faults_open = true;
    let control_worker = run_physical_control(control, requests, peer, session_id, direction);
    tokio::pin!(control_worker);
    loop {
        tokio::select! {
            result = interrupt.recv(&mut interrupt_buffer) => {
                let exit = match result {
                    Ok(0) => lifecycle.finish(ChannelExit::normal("peer-closed")),
                    Ok(length) => {
                        lifecycle.received(length);
                        report_count += 1;
                        let packet = RoutedPacket::source(interrupt_buffer[..length].to_vec());
                        let report_id = packet.bytes.get(1).copied().unwrap_or_default();
                        let should_log = observed_report_ids.insert(report_id)
                            || should_log_report_count(report_count);
                        if events.send(SourceEvent::Packet(packet)).is_err() {
                            lifecycle.finish(ChannelExit::normal("router-stopped"))
                        } else {
                            if should_log {
                                println!(
                                    "trackpad-source peer={peer} session={session_id} reports={report_count} report_id=0x{report_id:02x} bytes={length}"
                                );
                            }
                            continue;
                        }
                    }
                    Err(error) => lifecycle.finish(ChannelExit::error("receive-error", error)),
                };
                session::log_paired_disconnect(
                    "trackpad-source",
                    peer,
                    session_id,
                    direction,
                    started,
                    "interrupt",
                    &exit,
                );
                return None;
            },
            control_exit = &mut control_worker => {
                lifecycle.finish(ChannelExit::normal("paired-channel-ended"));
                session::log_paired_disconnect(
                    "trackpad-source",
                    peer,
                    session_id,
                    direction,
                    started,
                    "control",
                    &control_exit,
                );
                return None;
            },
            fault = link_faults.recv(), if link_faults_open => match fault {
                Some(fault) if link_fault_matches_session(&fault, peer, source_handle) => {
                    let exit = lifecycle.finish(ChannelExit::error(
                        "hci-link-fault",
                        format!(
                            "event={} handle=0x{:04x} status_code=0x{:02x}",
                            fault.event, fault.handle, fault.status
                        ),
                    ));
                    session::log_paired_disconnect(
                        "trackpad-source",
                        peer,
                        session_id,
                        direction,
                        started,
                        "hci-monitor",
                        &exit,
                    );
                    return Some(fault);
                }
                Some(_) => {}
                None => link_faults_open = false,
            },
        }
    }
}

fn physical_source_handle(adapter_name: &str, peer: &str) -> Option<u16> {
    match crate::hci_monitor::connection_snapshot(adapter_name, peer) {
        Ok(Some(snapshot)) => Some(snapshot.handle),
        Ok(None) => {
            crate::diagnostics::error(format!(
                "trackpad-source peer={peer} state=link-handle-unavailable adapter={adapter_name} cause=connection-absent"
            ));
            None
        }
        Err(error) => {
            crate::diagnostics::error(format!(
                "trackpad-source peer={peer} state=link-handle-unavailable adapter={adapter_name} error={error:?}"
            ));
            None
        }
    }
}

fn link_fault_matches_session(
    fault: &crate::hci_monitor::LinkFault,
    peer: &str,
    source_handle: Option<u16>,
) -> bool {
    fault.peer.eq_ignore_ascii_case(peer)
        && source_handle.is_some_and(|handle| fault.handle == handle)
}

async fn recover_physical_link(
    adapter_name: &str,
    device: &bluer::Device,
    peer: &str,
    fault: &crate::hci_monitor::LinkFault,
) -> bool {
    crate::diagnostics::error(format!(
        "trackpad-source peer={peer} handle=0x{:04x} state=recovery-started cause={} status_code=0x{:02x} action=disconnect-source-acl",
        fault.handle, fault.event, fault.status
    ));
    for attempt in 1..=PHYSICAL_LINK_RECOVERY_ATTEMPTS {
        match tokio::time::timeout(PHYSICAL_LINK_DISCONNECT_TIMEOUT, device.disconnect()).await {
            Ok(Ok(())) => crate::diagnostics::event(format!(
                "trackpad-source peer={peer} handle=0x{:04x} state=recovery-disconnect-returned attempt={attempt} result=success",
                fault.handle
            )),
            Ok(Err(error)) => crate::diagnostics::error(format!(
                "trackpad-source peer={peer} handle=0x{:04x} state=recovery-disconnect-returned attempt={attempt} result=error error={error:?}",
                fault.handle
            )),
            Err(_) => crate::diagnostics::error(format!(
                "trackpad-source peer={peer} handle=0x{:04x} state=recovery-disconnect-returned attempt={attempt} result=timeout timeout_ms={}",
                fault.handle,
                PHYSICAL_LINK_DISCONNECT_TIMEOUT.as_millis()
            )),
        }
        if wait_for_source_handle_clear(adapter_name, peer, fault.handle).await {
            crate::diagnostics::event(format!(
                "trackpad-source peer={peer} handle=0x{:04x} state=recovery-complete action=reconnect-source attempts={attempt}",
                fault.handle
            ));
            return true;
        }
    }
    crate::diagnostics::error(format!(
        "trackpad-source peer={peer} handle=0x{:04x} state=recovery-failed cause=source-acl-remained action=reset-trackpad-adapter attempts={PHYSICAL_LINK_RECOVERY_ATTEMPTS}",
        fault.handle
    ));
    false
}

async fn wait_for_source_handle_clear(adapter_name: &str, peer: &str, handle: u16) -> bool {
    let deadline = Instant::now() + PHYSICAL_LINK_CLEAR_TIMEOUT;
    loop {
        match crate::hci_monitor::connection_snapshot(adapter_name, peer) {
            Ok(snapshot) if !snapshot_has_handle(snapshot, handle) => return true,
            Ok(_) | Err(_) => {}
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(PHYSICAL_LINK_CLEAR_POLL_INTERVAL).await;
    }
}

fn snapshot_has_handle(
    snapshot: Option<crate::hci_monitor::ConnectionSnapshot>,
    handle: u16,
) -> bool {
    snapshot.is_some_and(|snapshot| snapshot.handle == handle)
}

async fn power_cycle_trackpad_adapter(
    adapter: &bluer::Adapter,
    adapter_name: &str,
    fault: &crate::hci_monitor::LinkFault,
) -> Result<()> {
    crate::diagnostics::error(format!(
        "trackpad-source peer={} handle=0x{:04x} state=adapter-recovery-started adapter={adapter_name} cause={} status_code=0x{:02x} action=power-cycle keyboard_adapter_affected=false",
        fault.peer, fault.handle, fault.event, fault.status
    ));
    adapter
        .set_powered(false)
        .await
        .wrap_err_with(|| format!("failed to power off {adapter_name} for link recovery"))?;
    tokio::time::sleep(TRACKPAD_ADAPTER_RESET_DELAY).await;
    adapter
        .set_powered(true)
        .await
        .wrap_err_with(|| format!("failed to power on {adapter_name} after link recovery"))?;
    crate::diagnostics::event(format!(
        "trackpad-source peer={} state=adapter-recovery-complete adapter={adapter_name} action=restart-service keyboard_adapter_affected=false",
        fault.peer
    ));
    Ok(())
}

async fn run_physical_control(
    control: SeqPacket,
    mut requests: mpsc::Receiver<PhysicalRequest>,
    peer: &str,
    session_id: u64,
    direction: &'static str,
) -> ChannelExit {
    let mut lifecycle =
        ChannelLifecycle::new("trackpad-source", peer, session_id, "control", direction);
    let mut control_ready = true;
    while let Some(request) = requests.recv().await {
        if !control_ready {
            let _ = request.response.send(Err(
                "physical trackpad control channel is not ready".to_owned()
            ));
            continue;
        }
        let request_bytes = request.packet.len();
        let response = transact_control(&control, &request.packet)
            .await
            .map_err(|error| format!("{error:#}"));
        lifecycle.sent(request_bytes);
        if let Ok(response) = &response {
            lifecycle.received(response.len());
        }
        if let Err(error) = &response {
            control_ready = false;
            crate::diagnostics::error(format!(
                "trackpad-source peer={peer} session={session_id} channel=control state=not-ready error={error:?}"
            ));
        }
        let _ = request.response.send(response);
    }
    lifecycle.finish(ChannelExit::normal("control-request-queue-closed"))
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

async fn wait_for_central_host_role(
    adapter_name: &str,
    peer: &str,
) -> Result<crate::hci_monitor::ConnectionSnapshot> {
    let deadline = Instant::now() + HOST_ROLE_SETTLE_TIMEOUT;
    let mut last_snapshot = None;
    let mut last_error = None;
    loop {
        match crate::hci_monitor::connection_snapshot(adapter_name, peer) {
            Ok(Some(snapshot)) if snapshot.role == crate::hci_monitor::ConnectionRole::Central => {
                return Ok(snapshot);
            }
            Ok(Some(snapshot)) => last_snapshot = Some(snapshot),
            Ok(None) => {}
            Err(error) => last_error = Some(error),
        }
        if Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(HOST_ROLE_POLL_INTERVAL).await;
    }
    if let Some(snapshot) = last_snapshot {
        bail!(
            "host ACL role remained {} on {adapter_name} handle 0x{:04x}",
            snapshot.role.as_str(),
            snapshot.handle
        );
    }
    if let Some(error) = last_error {
        return Err(error).wrap_err("failed to inspect host ACL role");
    }
    bail!("host ACL was absent from {adapter_name} after HID channels connected")
}

async fn maintain_outbound_host(options: OutboundHostOptions) {
    let OutboundHostOptions {
        adapter,
        adapter_name,
        local_address,
        remote_address,
        peer_events,
        source_rx,
        forwarded_reports,
        connection_gate,
    } = options;
    let peer = remote_address.to_string();
    let device = match adapter.device(remote_address) {
        Ok(device) => device,
        Err(error) => {
            crate::diagnostics::error(format!(
                "trackpad-hid peer={peer} direction=outbound state=stopped cause=bluez-device-unavailable error={error:?}"
            ));
            return;
        }
    };
    loop {
        let connection = {
            let _guard = connection_gate.lock().await;
            connect_hid_peer(local_address, remote_address, None).await
        };
        match connection {
            Ok((control, interrupt)) => {
                let snapshot = match wait_for_central_host_role(&adapter_name, &peer).await {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        drop(control);
                        drop(interrupt);
                        crate::diagnostics::error(format!(
                            "trackpad-hid peer={peer} direction=outbound state=role-repair error={error:#}"
                        ));
                        if let Err(disconnect_error) = device.disconnect().await {
                            crate::diagnostics::error(format!(
                                "trackpad-hid peer={peer} direction=outbound state=role-repair-disconnect-failed error={disconnect_error:?}"
                            ));
                        }
                        tokio::time::sleep(HOST_ROLE_REPAIR_DELAY).await;
                        continue;
                    }
                };
                println!(
                    "trackpad-hid peer={peer} handle=0x{:04x} role=central authenticated={} encrypted={} state=verified",
                    snapshot.handle, snapshot.authenticated, snapshot.encrypted
                );
                let id = session::next_session_id();
                let started = Instant::now();
                let (packet_tx, packet_rx) = mpsc::unbounded_channel();
                if peer_events
                    .send(PeerEvent::Connected {
                        address: peer.clone(),
                        id,
                        packets: packet_tx,
                    })
                    .is_err()
                {
                    crate::diagnostics::event(format!(
                        "trackpad-hid peer={peer} session={id} channels=control,interrupt direction=outbound state=disconnected cause=router-stopped duration_ms=0"
                    ));
                    return;
                }
                println!("trackpad-hid peer={peer} session={id} channels=control,interrupt direction=outbound state=connected");
                let (trigger_channel, exit) = tokio::select! {
                    exit = handle_host_control(
                        control,
                        peer.clone(),
                        source_rx.clone(),
                        id,
                        "outbound",
                    ) => ("control", exit),
                    exit = handle_routed_interrupt(
                        interrupt,
                        peer.clone(),
                        packet_rx,
                        forwarded_reports.clone(),
                        id,
                        "outbound",
                    ) => ("interrupt", exit),
                };
                session::log_paired_disconnect(
                    "trackpad-hid",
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
                    "trackpad-hid peer={peer} direction=outbound state=retry error={error:#}"
                ));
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

#[derive(Debug, Eq, PartialEq)]
enum HostControlDecision {
    Virtual(Vec<u8>),
    NotReady,
    Physical,
}

#[derive(Debug, Eq, PartialEq)]
struct PhysicalResponseFailure {
    cause: &'static str,
    error: String,
}

fn host_control_decision(
    packet: &[u8],
    state: &mut VirtualControlState,
    source_available: bool,
) -> HostControlDecision {
    if let Some(response) = virtual_control_response(packet, state) {
        HostControlDecision::Virtual(response)
    } else if source_available {
        HostControlDecision::Physical
    } else {
        HostControlDecision::NotReady
    }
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

async fn await_physical_response(
    response_rx: oneshot::Receiver<std::result::Result<Vec<u8>, String>>,
    timeout: Duration,
) -> std::result::Result<Vec<u8>, PhysicalResponseFailure> {
    match tokio::time::timeout(timeout, response_rx).await {
        Ok(Ok(Ok(response))) => Ok(response),
        Ok(Ok(Err(error))) => Err(PhysicalResponseFailure {
            cause: "physical-control-error",
            error,
        }),
        Ok(Err(_)) => Err(PhysicalResponseFailure {
            cause: "physical-response-channel-closed",
            error: "physical response sender was dropped".to_owned(),
        }),
        Err(_) => Err(PhysicalResponseFailure {
            cause: "physical-response-timeout",
            error: "timed out waiting for physical response worker".to_owned(),
        }),
    }
}

async fn handle_host_control(
    socket: SeqPacket,
    peer: String,
    source_rx: watch::Receiver<Option<PhysicalSender>>,
    session_id: u64,
    direction: &'static str,
) -> ChannelExit {
    let mut lifecycle = ChannelLifecycle::new(
        "trackpad-hid",
        peer.clone(),
        session_id,
        "control",
        direction,
    );
    let mut buffer = [0_u8; 512];
    let mut virtual_state = VirtualControlState::default();
    loop {
        let length = match socket.recv(&mut buffer).await {
            Ok(0) => return lifecycle.finish(ChannelExit::normal("peer-closed")),
            Ok(length) => length,
            Err(error) => {
                return lifecycle.finish(ChannelExit::error("receive-error", error));
            }
        };
        lifecycle.received(length);
        let packet = buffer[..length].to_vec();
        println!("trackpad-hid peer={peer} channel=control received={packet:02x?}");
        let source = source_rx.borrow().clone();
        match host_control_decision(&packet, &mut virtual_state, source.is_some()) {
            HostControlDecision::Virtual(response) => {
                println!(
                    "trackpad-hid peer={peer} channel=control policy=virtual response={response:02x?}"
                );
                if let Err(error) = socket.send(&response).await {
                    return lifecycle.finish(ChannelExit::error("send-error", error));
                }
                lifecycle.sent(response.len());
                continue;
            }
            HostControlDecision::NotReady => {
                if let Err(error) = socket.send(&HID_NOT_READY_RESPONSE).await {
                    return lifecycle.finish(ChannelExit::error("not-ready-send-error", error));
                }
                lifecycle.sent(1);
                continue;
            }
            HostControlDecision::Physical => {}
        }

        let source = source.expect("physical decision requires an available source");
        let (response_tx, response_rx) = oneshot::channel();
        if source
            .send(PhysicalRequest {
                packet,
                response: response_tx,
            })
            .await
            .is_err()
        {
            crate::diagnostics::error(format!(
                "trackpad-hid peer={peer} session={session_id} channel=control state=not-ready cause=physical-request-queue-closed"
            ));
            if let Err(error) = socket.send(&HID_NOT_READY_RESPONSE).await {
                return lifecycle.finish(ChannelExit::error("not-ready-send-error", error));
            }
            lifecycle.sent(1);
            continue;
        }
        match await_physical_response(response_rx, CONTROL_TIMEOUT + Duration::from_millis(250))
            .await
        {
            Ok(response) => {
                println!("trackpad-hid peer={peer} channel=control response={response:02x?}");
                if let Err(error) = socket.send(&response).await {
                    return lifecycle.finish(ChannelExit::error("send-error", error));
                }
                lifecycle.sent(response.len());
            }
            Err(failure) => {
                crate::diagnostics::error(format!(
                    "trackpad-hid peer={peer} session={session_id} channel=control state=not-ready cause={} error={:?}",
                    failure.cause, failure.error
                ));
                if let Err(error) = socket.send(&HID_NOT_READY_RESPONSE).await {
                    return lifecycle.finish(ChannelExit::error("not-ready-send-error", error));
                }
                lifecycle.sent(1);
            }
        }
    }
}

async fn handle_transport_interrupt(
    socket: SeqPacket,
    peer: String,
    session_id: u64,
    direction: &'static str,
) -> ChannelExit {
    let mut lifecycle = ChannelLifecycle::new(
        "trackpad-hid",
        peer.clone(),
        session_id,
        "interrupt",
        direction,
    );
    force_active_link(&socket, &peer, "host-interrupt");
    if let Err(error) = socket.send(TRACKPAD_RELEASE_PACKET).await {
        return lifecycle.finish(ChannelExit::error("initialization-send-error", error));
    }
    lifecycle.sent(TRACKPAD_RELEASE_PACKET.len());
    let mut buffer = [0_u8; 512];
    loop {
        match socket.recv(&mut buffer).await {
            Ok(0) => return lifecycle.finish(ChannelExit::normal("peer-closed")),
            Ok(length) => {
                lifecycle.received(length);
                println!(
                    "trackpad-hid peer={peer} channel=interrupt received={:02x?}",
                    &buffer[..length]
                );
            }
            Err(error) => return lifecycle.finish(ChannelExit::error("receive-error", error)),
        }
    }
}

async fn handle_routed_interrupt(
    socket: SeqPacket,
    peer: String,
    mut packets: mpsc::UnboundedReceiver<RoutedPacket>,
    forwarded_reports: crate::hci_latency::ForwardedReportRegistration,
    session_id: u64,
    direction: &'static str,
) -> ChannelExit {
    let mut lifecycle = ChannelLifecycle::new(
        "trackpad-hid",
        peer.clone(),
        session_id,
        "interrupt",
        direction,
    );
    force_active_link(&socket, &peer, "host-interrupt");
    if let Err(error) = socket.send(TRACKPAD_RELEASE_PACKET).await {
        return lifecycle.finish(ChannelExit::error("initialization-send-error", error));
    }
    lifecycle.sent(TRACKPAD_RELEASE_PACKET.len());
    let mut buffer = [0_u8; 512];
    let mut sent_count = 0_u64;
    let mut latency = ForwardLatencyStats::default();
    let mut completion_registration_open = true;
    loop {
        tokio::select! {
            result = socket.recv(&mut buffer) => match result {
                Ok(0) => return lifecycle.finish(ChannelExit::normal("peer-closed")),
                Ok(length) => {
                    lifecycle.received(length);
                    println!(
                        "trackpad-hid peer={peer} channel=interrupt received={:02x?}",
                        &buffer[..length]
                    );
                }
                Err(error) => {
                    return lifecycle.finish(ChannelExit::error("receive-error", error));
                }
            },
            packet = packets.recv() => match packet {
                Some(packet) => {
                    if packet.measure_completion
                        && completion_registration_open
                        && !forwarded_reports.register(&peer, &packet.bytes, packet.received_at)
                    {
                        completion_registration_open = false;
                        crate::diagnostics::error(format!(
                            "bluetooth-acl-monitor peer={peer} state=forwarding-registration-closed"
                        ));
                    }
                    let send_started = Instant::now();
                    let queue_delay = send_started.saturating_duration_since(packet.received_at);
                    if let Err(error) = socket.send(&packet.bytes).await {
                        return lifecycle.finish(ChannelExit::error("send-error", error));
                    }
                    lifecycle.sent(packet.bytes.len());
                    let send_delay = send_started.elapsed();
                    let total_delay = packet.received_at.elapsed();
                    sent_count += 1;
                    latency.record(queue_delay, send_delay, total_delay);
                    if should_log_report_count(sent_count) {
                        println!(
                            "trackpad-hid peer={peer} channel=interrupt reports_sent={sent_count} {}",
                            latency.summary()
                        );
                        latency.clear();
                    }
                }
                None => return lifecycle.finish(ChannelExit::normal("routing-queue-closed")),
            }
        }
    }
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
        Err(error) => crate::diagnostics::error(format!(
            "trackpad-hid peer={peer} channel={channel} power=force-active state=failed error={error:?}"
        )),
    }
}

fn dispatch_source_packet(
    peers: &mut BTreeMap<String, PeerChannel>,
    report_flows: &mut BTreeMap<String, NativeReportFlow>,
    address: &str,
    packet: RoutedPacket,
    flow_enabled: bool,
) {
    if !packet.is_native() || !flow_enabled {
        dispatch_packet(peers, address, packet, "source-report");
        return;
    }
    if !peers.contains_key(address) {
        report_flows.entry(address.to_owned()).or_default().reset();
        dispatch_packet(peers, address, packet, "native-report");
        return;
    }

    let action = report_flows
        .entry(address.to_owned())
        .or_default()
        .offer(packet);
    match action {
        ReportFlowAction::Send(packet) => {
            if !dispatch_packet(peers, address, packet, "native-report") {
                report_flows.entry(address.to_owned()).or_default().reset();
            }
        }
        ReportFlowAction::Hold {
            metrics,
            should_log,
        } => {
            if should_log {
                log_report_flow(address, "congested", "retain-latest", metrics);
            }
        }
    }
}

fn complete_source_packet(
    peers: &mut BTreeMap<String, PeerChannel>,
    report_flows: &mut BTreeMap<String, NativeReportFlow>,
    address: &str,
) {
    let Some(flow) = report_flows.get_mut(address) else {
        return;
    };
    let completion = flow.complete();
    if completion.resumed {
        log_report_flow(address, "drained", "native-forwarding", completion.metrics);
    }
    if let Some(packet) = completion.packet {
        if !dispatch_packet(peers, address, packet, "completion-credit") {
            report_flows.entry(address.to_owned()).or_default().reset();
        }
    }
}

fn log_report_flow(peer: &str, state: &str, action: &str, metrics: ReportFlowMetrics) {
    crate::diagnostics::event(format!(
        "trackpad-flow peer={peer} state={state} action={action} in_flight={} pending_release={} latest={} deferred={} superseded={}",
        metrics.in_flight,
        metrics.has_pending_release,
        metrics.has_latest,
        metrics.deferred,
        metrics.superseded,
    ));
}

fn dispatch_packet(
    peers: &mut BTreeMap<String, PeerChannel>,
    address: &str,
    packet: RoutedPacket,
    source: &str,
) -> bool {
    let Some(peer) = peers.get(address) else {
        eprintln!("trackpad-route destination={address} source={source} state=unavailable");
        return false;
    };
    if peer.packets.send(packet).is_err() {
        peers.remove(address);
        crate::diagnostics::error(format!(
            "trackpad-route destination={address} source={source} state=disconnected cause=routing-queue-closed"
        ));
        return false;
    }
    true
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

    const RECORDED_MACOS_STARTUP: &[&[u8]] = &[
        &[0x53, 0xf1, 0x02, 0x01],
        &[0x53, 0xff, 0x00],
        &[0x43, 0xf1],
        &[0x53, 0xff, 0xbb],
        &[0x43, 0xf0],
        &[0x53, 0xc6, 0x01, 0x18, 0x02, 0x20],
        &[0x53, 0xff, 0xbc],
        &[0x43, 0xf0],
        &[0x53, 0xff, 0x34],
        &[0x43, 0xf0],
        &[0x53, 0xff, 0x90],
        &[0x41, 0xf0],
        &[0x53, 0xf1, 0x01, 0xdb],
        &[0x53, 0xff, 0x01],
        &[0x43, 0xf1],
        &[0x53, 0xff, 0xe0],
        &[0x43, 0xf0],
        &[0x53, 0xff, 0xdb],
        &[0x43, 0xf1],
        &[0x53, 0xff, 0x14],
        &[0x43, 0xf0],
        &[0x43, 0x4a],
        &[0x53, 0xff, 0xc5],
        &[0x43, 0xf0],
        &[0x53, 0xff, 0xb8],
        &[0x43, 0xf0],
        &[0x53, 0xff, 0xbb],
        &[0x43, 0xf0],
        &[0x53, 0xf2, 0x21, 0x01],
    ];
    const RECORDED_OMARCHY_STARTUP: &[&[u8]] = &[
        &[0x53, 0xf1, 0x02, 0x01],
        &[0x41, 0x90],
        &[0x41, 0x90],
        &[0x41, 0x90],
    ];

    async fn replay_source_absent(label: &str, requests: &[&[u8]]) -> VirtualControlState {
        let mut state = VirtualControlState::default();
        for request in requests {
            tokio::task::yield_now().await;
            let decision = host_control_decision(request, &mut state, false);
            assert!(
                matches!(decision, HostControlDecision::Virtual(_)),
                "{label} request was not virtualized while the source was absent: {request:02x?} -> {decision:?}"
            );
        }
        state
    }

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

    #[tokio::test]
    async fn recorded_host_startups_are_source_independent_and_isolated() {
        let (macos, omarchy) = tokio::join!(
            replay_source_absent("macOS", RECORDED_MACOS_STARTUP),
            replay_source_absent("Omarchy", RECORDED_OMARCHY_STARTUP),
        );

        assert_eq!(macos.selector, Some(0xbb));
        assert_eq!(omarchy.selector, None);
    }

    #[tokio::test]
    async fn duplicate_macos_initialization_remains_source_independent() {
        let mut requests = RECORDED_MACOS_STARTUP.to_vec();
        requests.extend_from_slice(RECORDED_MACOS_STARTUP);
        let state = replay_source_absent("duplicate macOS", &requests).await;
        assert_eq!(state.selector, Some(0xbb));
    }

    #[test]
    fn source_sleep_and_reconnect_preserve_virtual_host_state() {
        let mut state = VirtualControlState::default();
        assert_eq!(
            host_control_decision(&[0x53, 0xff, 0xbb], &mut state, false),
            HostControlDecision::Virtual(vec![0x00])
        );
        assert_eq!(
            host_control_decision(&[0x43, 0xaa], &mut state, false),
            HostControlDecision::NotReady
        );
        assert_eq!(
            host_control_decision(&[0x43, 0xaa], &mut state, true),
            HostControlDecision::Physical
        );
        assert_eq!(
            host_control_decision(&[0x43, 0xf0], &mut state, false),
            HostControlDecision::Virtual(vec![
                0xa3, 0xf0, 0xbb, 0x01, 0x00, 0x71, 0x08, 0x20, 0x00, 0x15, 0x05, 0x30, 0x00, 0x18,
                0x03,
            ])
        );
    }

    #[tokio::test]
    async fn physical_control_timeout_has_not_ready_cause() {
        let (response_tx, response_rx) = oneshot::channel();
        let failure = await_physical_response(response_rx, Duration::from_millis(1))
            .await
            .unwrap_err();
        drop(response_tx);

        assert_eq!(failure.cause, "physical-response-timeout");
        assert_eq!(HID_NOT_READY_RESPONSE, [0x01]);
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

    #[test]
    fn link_faults_target_only_the_current_physical_session() {
        let fault = crate::hci_monitor::LinkFault {
            peer: "00:81:2A:90:96:9A".to_owned(),
            handle: 8,
            event: "encryption-key-refresh",
            status: 0x22,
        };

        assert!(link_fault_matches_session(
            &fault,
            "00:81:2a:90:96:9a",
            Some(8)
        ));
        assert!(!link_fault_matches_session(
            &fault,
            "00:81:2A:90:96:9A",
            Some(9)
        ));
        assert!(!link_fault_matches_session(
            &fault,
            "E8:BF:B8:59:59:06",
            Some(8)
        ));
        assert!(!link_fault_matches_session(
            &fault,
            "00:81:2A:90:96:9A",
            None
        ));
    }

    #[test]
    fn source_recovery_waits_only_for_the_failed_handle() {
        let old = crate::hci_monitor::ConnectionSnapshot {
            handle: 8,
            role: crate::hci_monitor::ConnectionRole::Central,
            authenticated: true,
            encrypted: true,
        };
        let replacement = crate::hci_monitor::ConnectionSnapshot { handle: 9, ..old };

        assert!(snapshot_has_handle(Some(old), 8));
        assert!(!snapshot_has_handle(Some(replacement), 8));
        assert!(!snapshot_has_handle(None, 8));
    }

    #[tokio::test]
    async fn physical_connection_race_prefers_ready_inbound_channels() {
        let mut outbound = Box::pin(async { "outbound" });
        let result = race_inbound_first(async { "inbound" }, outbound.as_mut()).await;
        assert!(matches!(result, ConnectionRace::Inbound("inbound")));
    }

    #[tokio::test]
    async fn physical_inbound_preempts_retry_backoff() {
        let inbound = async {
            tokio::time::sleep(Duration::from_millis(1)).await;
            "inbound"
        };
        let mut retry = Box::pin(async {
            tokio::time::sleep(Duration::from_millis(50)).await;
        });
        let result = race_inbound_first(inbound, retry.as_mut()).await;
        assert!(matches!(result, ConnectionRace::Inbound("inbound")));
    }

    #[tokio::test]
    async fn physical_connection_race_uses_outbound_while_inbound_is_pending() {
        let mut outbound = Box::pin(async { "outbound" });
        let result =
            race_inbound_first(std::future::pending::<&'static str>(), outbound.as_mut()).await;
        assert!(matches!(result, ConnectionRace::Outbound("outbound")));
    }

    fn native_test_packet(marker: u8) -> RoutedPacket {
        let mut bytes = vec![0xa1, 0x31, marker, 0, 0];
        bytes.extend_from_slice(&[0; 9]);
        RoutedPacket::source(bytes)
    }

    fn sent_packet(action: ReportFlowAction) -> RoutedPacket {
        let ReportFlowAction::Send(packet) = action else {
            panic!("expected report to be admitted");
        };
        packet
    }

    #[test]
    fn native_report_flow_bounds_in_flight_and_keeps_latest_state() {
        let mut flow = NativeReportFlow::new(2);
        assert_eq!(sent_packet(flow.offer(native_test_packet(1))).bytes[2], 1);
        assert_eq!(sent_packet(flow.offer(native_test_packet(2))).bytes[2], 2);

        let ReportFlowAction::Hold { metrics, .. } = flow.offer(native_test_packet(3)) else {
            panic!("expected a held report");
        };
        assert_eq!(metrics.in_flight, 2);
        assert!(metrics.has_latest);
        assert_eq!(metrics.deferred, 1);
        assert_eq!(metrics.superseded, 0);

        let ReportFlowAction::Hold { metrics, .. } = flow.offer(native_test_packet(4)) else {
            panic!("expected a superseding report");
        };
        assert_eq!(metrics.superseded, 1);

        let completion = flow.complete();
        assert_eq!(completion.packet.unwrap().bytes[2], 4);
        assert_eq!(completion.metrics.in_flight, 2);
        let completion = flow.complete();
        assert!(completion.packet.is_none());
        assert!(completion.resumed);
        assert_eq!(completion.metrics.in_flight, 1);
    }

    #[test]
    fn native_report_flow_preserves_release_before_a_new_contact_epoch() {
        let mut flow = NativeReportFlow::new(1);
        let _ = sent_packet(flow.offer(native_test_packet(1)));
        assert!(matches!(
            flow.offer(native_test_packet(2)),
            ReportFlowAction::Hold { .. }
        ));
        assert!(matches!(
            flow.offer(RoutedPacket::source(TRACKPAD_RELEASE_PACKET.to_vec())),
            ReportFlowAction::Hold { .. }
        ));
        assert!(matches!(
            flow.offer(native_test_packet(3)),
            ReportFlowAction::Hold { .. }
        ));

        let release = flow.complete().packet.unwrap();
        assert_eq!(release.bytes, TRACKPAD_RELEASE_PACKET);
        let new_contact = flow.complete().packet.unwrap();
        assert_eq!(new_contact.bytes[2], 3);
        assert!(flow.complete().packet.is_none());
    }

    #[test]
    fn routed_native_reports_wait_for_completion_credit() {
        let peer = "68:5E:DD:55:7F:56".to_owned();
        let (packets, mut received) = mpsc::unbounded_channel();
        let mut peers = [(peer.clone(), PeerChannel { id: 1, packets })]
            .into_iter()
            .collect();
        let mut flows = [(peer.clone(), NativeReportFlow::new(1))]
            .into_iter()
            .collect();

        dispatch_source_packet(&mut peers, &mut flows, &peer, native_test_packet(1), true);
        dispatch_source_packet(&mut peers, &mut flows, &peer, native_test_packet(2), true);
        assert_eq!(received.try_recv().unwrap().bytes[2], 1);
        assert!(received.try_recv().is_err());

        complete_source_packet(&mut peers, &mut flows, &peer);
        assert_eq!(received.try_recv().unwrap().bytes[2], 2);
    }

    #[test]
    fn native_passthrough_remains_available_without_completion_monitor() {
        let peer = "68:5E:DD:55:7F:56".to_owned();
        let (packets, mut received) = mpsc::unbounded_channel();
        let mut peers = [(peer.clone(), PeerChannel { id: 1, packets })]
            .into_iter()
            .collect();
        let mut flows = [(peer.clone(), NativeReportFlow::new(1))]
            .into_iter()
            .collect();

        for marker in [1, 2] {
            dispatch_source_packet(
                &mut peers,
                &mut flows,
                &peer,
                native_test_packet(marker),
                false,
            );
        }
        assert_eq!(received.try_recv().unwrap().bytes[2], 1);
        assert_eq!(received.try_recv().unwrap().bytes[2], 2);
    }

    #[test]
    fn native_report_flow_clear_and_reset_never_release_extra_credits() {
        let mut flow = NativeReportFlow::new(1);
        let _ = sent_packet(flow.offer(native_test_packet(1)));
        let _ = flow.offer(native_test_packet(2));
        flow.clear_pending();
        assert!(flow.complete().packet.is_none());
        assert_eq!(flow.metrics().in_flight, 0);
        assert!(flow.complete().packet.is_none());
        assert_eq!(flow.metrics().in_flight, 0);

        let _ = sent_packet(flow.offer(native_test_packet(3)));
        flow.reset();
        assert_eq!(flow.metrics().in_flight, 0);
        assert!(!flow.metrics().has_latest);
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
    fn formats_payload_free_backlog_evidence_arguments() {
        let metrics = crate::backlog::WindowMetrics {
            peer: "68:5E:DD:55:7F:56".to_owned(),
            samples: 64,
            p50: Duration::from_millis(400),
            p95: Duration::from_millis(700),
            p99: Duration::from_millis(800),
            maximum: Duration::from_millis(900),
            consecutive_severe_windows: 2,
        };
        assert_eq!(
            backlog_evidence_args(&metrics),
            [
                "68:5E:DD:55:7F:56",
                "64",
                "400000",
                "700000",
                "800000",
                "900000",
                "2",
            ]
            .map(str::to_owned)
        );
    }

    #[test]
    fn classifies_inactive_host_recovery_output() {
        let complete = "host-recovery state=disconnected peer=mac";
        let deferred = "host-recovery state=deferred peer=mac";
        assert!(matches!(
            parse_host_recovery_output(complete).unwrap(),
            HostRecoveryOutcome::Complete(summary) if summary == complete
        ));
        assert!(matches!(
            parse_host_recovery_output(deferred).unwrap(),
            HostRecoveryOutcome::Deferred(summary) if summary == deferred
        ));
        assert!(parse_host_recovery_output("unexpected").is_err());
    }

    #[test]
    fn schedules_only_inactive_pending_host_recoveries() {
        let mac = "68:5E:DD:55:7F:56".to_owned();
        let omarchy = "E8:BF:B8:59:59:06".to_owned();
        let mut pending = [mac.clone(), omarchy.clone()].into_iter().collect();

        assert_eq!(
            take_inactive_recoveries(&mut pending, &BTreeSet::new(), &mac),
            vec![omarchy]
        );
        assert_eq!(pending, [mac].into_iter().collect());
    }

    #[test]
    fn leaves_an_in_progress_recovery_pending() {
        let mac = "68:5E:DD:55:7F:56".to_owned();
        let mut pending = [mac.clone()].into_iter().collect();
        let in_progress = [mac.clone()].into_iter().collect();

        assert!(take_inactive_recoveries(&mut pending, &in_progress, "other").is_empty());
        assert_eq!(pending, [mac].into_iter().collect());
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

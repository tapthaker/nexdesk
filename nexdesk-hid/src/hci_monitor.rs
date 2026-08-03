use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    mem::size_of,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    thread,
    time::{Duration, Instant},
};

use tokio::sync::mpsc;

use crate::diagnostics;

const AF_BLUETOOTH: libc::c_int = 31;
const BTPROTO_HCI: libc::c_int = 1;
const SOL_HCI: libc::c_int = 0;
const HCI_FILTER: libc::c_int = 2;
const HCI_CHANNEL_RAW: u16 = 0;
const HCI_EVENT_PKT: u8 = 0x04;
const MAX_CONNECTIONS: usize = 32;
const HCI_LM_CENTRAL: u32 = 0x0001;
const HCI_LM_AUTHENTICATED: u32 = 0x0002;
const HCI_LM_ENCRYPTED: u32 = 0x0004;
const HCIGETCONNLIST: libc::c_ulong =
    ((2_u64 << 30) | ((size_of::<libc::c_int>() as u64) << 16) | (b'H' as u64) << 8 | 212)
        as libc::c_ulong;

const EVT_CONNECTION_COMPLETE: u8 = 0x03;
const EVT_CONNECTION_REQUEST: u8 = 0x04;
const EVT_DISCONNECTION_COMPLETE: u8 = 0x05;
const EVT_AUTHENTICATION_COMPLETE: u8 = 0x06;
const EVT_ENCRYPTION_CHANGE: u8 = 0x08;
const EVT_HARDWARE_ERROR: u8 = 0x10;
const EVT_ROLE_CHANGE: u8 = 0x12;
const EVT_MODE_CHANGE: u8 = 0x14;
const EVT_DATA_BUFFER_OVERFLOW: u8 = 0x1a;
const EVT_ENCRYPTION_KEY_REFRESH_COMPLETE: u8 = 0x30;
const EVT_LE_META: u8 = 0x3e;

const LE_CONNECTION_COMPLETE: u8 = 0x01;
const LE_CONNECTION_UPDATE_COMPLETE: u8 = 0x03;
const LE_ENHANCED_CONNECTION_COMPLETE: u8 = 0x0a;
const LE_ENHANCED_CONNECTION_COMPLETE_V2: u8 = 0x29;

#[repr(C)]
struct SockAddrHci {
    family: libc::sa_family_t,
    device: u16,
    channel: u16,
}

#[repr(C)]
#[derive(Default)]
struct HciFilter {
    type_mask: u32,
    event_mask: [u32; 2],
    opcode: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct BdAddr {
    bytes: [u8; 6],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct HciConnectionInfo {
    handle: u16,
    address: BdAddr,
    link_type: u8,
    outbound: u8,
    state: u16,
    link_mode: u32,
}

#[repr(C)]
struct HciConnectionList {
    device_id: u16,
    connection_count: u16,
    connections: [HciConnectionInfo; MAX_CONNECTIONS],
}

impl HciConnectionList {
    fn new(device_id: u16) -> Self {
        Self {
            device_id,
            connection_count: MAX_CONNECTIONS as u16,
            connections: [HciConnectionInfo::default(); MAX_CONNECTIONS],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionRole {
    Central,
    Peripheral,
}

impl ConnectionRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Central => "central",
            Self::Peripheral => "peripheral",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionSnapshot {
    pub handle: u16,
    pub role: ConnectionRole,
    pub authenticated: bool,
    pub encrypted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkFault {
    pub peer: String,
    pub handle: u16,
    pub event: &'static str,
    pub status: u8,
}

pub struct Monitor {
    pub link_faults: mpsc::UnboundedReceiver<LinkFault>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HciEvent {
    ConnectionRequest {
        peer: String,
        transport: &'static str,
    },
    ConnectionComplete {
        status: u8,
        handle: u16,
        peer: String,
        transport: &'static str,
        encrypted: bool,
    },
    LeConnectionComplete {
        status: u8,
        handle: u16,
        peer: String,
        role: &'static str,
        interval: u16,
        latency: u16,
        supervision_timeout: u16,
    },
    DisconnectionComplete {
        status: u8,
        handle: u16,
        reason: u8,
    },
    AuthenticationComplete {
        status: u8,
        handle: u16,
    },
    EncryptionChange {
        status: u8,
        handle: u16,
        enabled: bool,
    },
    EncryptionKeyRefreshComplete {
        status: u8,
        handle: u16,
    },
    RoleChange {
        status: u8,
        peer: String,
        role: &'static str,
    },
    ModeChange {
        status: u8,
        handle: u16,
        mode: &'static str,
        interval: u16,
    },
    LeConnectionUpdate {
        status: u8,
        handle: u16,
        interval: u16,
        latency: u16,
        supervision_timeout: u16,
    },
    HardwareError {
        code: u8,
    },
    DataBufferOverflow {
        transport: &'static str,
    },
}

#[derive(Debug)]
struct LinkState {
    peer: String,
    transport: &'static str,
    direction: &'static str,
    role: &'static str,
    authenticated: bool,
    encrypted: bool,
    mode: &'static str,
    connected_at: Option<Instant>,
}

struct MonitorState {
    adapter: String,
    links: BTreeMap<u16, LinkState>,
    inbound_requests: BTreeSet<String>,
    link_faults: mpsc::UnboundedSender<LinkFault>,
}

impl MonitorState {
    fn new(adapter: String, link_faults: mpsc::UnboundedSender<LinkFault>) -> Self {
        Self {
            adapter,
            links: BTreeMap::new(),
            inbound_requests: BTreeSet::new(),
            link_faults,
        }
    }

    fn seed(&mut self, connections: &[HciConnectionInfo]) {
        for connection in connections {
            let peer = format_address(connection.address.bytes);
            let link = LinkState {
                peer: peer.clone(),
                transport: transport_name(connection.link_type),
                direction: if connection.outbound != 0 {
                    "outbound"
                } else {
                    "inbound"
                },
                role: if connection.link_mode & HCI_LM_CENTRAL != 0 {
                    "central"
                } else {
                    "peripheral"
                },
                authenticated: connection.link_mode & HCI_LM_AUTHENTICATED != 0,
                encrypted: connection.link_mode & HCI_LM_ENCRYPTED != 0,
                mode: "unknown",
                connected_at: None,
            };
            diagnostics::event(format!(
                "bluetooth-link adapter={} peer={} handle=0x{:04x} transport={} direction={} role={} authenticated={} encrypted={} mode={} state=observed source=kernel-connection-list kernel_state={}",
                self.adapter,
                peer,
                connection.handle,
                link.transport,
                link.direction,
                link.role,
                link.authenticated,
                link.encrypted,
                link.mode,
                connection.state
            ));
            self.links.insert(connection.handle, link);
        }
    }

    fn apply(&mut self, event: HciEvent) {
        match event {
            HciEvent::ConnectionRequest { peer, transport } => {
                self.inbound_requests.insert(peer.clone());
                diagnostics::event(format!(
                    "bluetooth-link adapter={} peer={} transport={} direction=inbound state=connection-requested",
                    self.adapter, peer, transport
                ));
            }
            HciEvent::ConnectionComplete {
                status,
                handle,
                peer,
                transport,
                encrypted,
            } => {
                if status != 0 {
                    diagnostics::error(format!(
                        "bluetooth-link adapter={} peer={} transport={} state=connect-failed status_code=0x{status:02x} status={}",
                        self.adapter,
                        peer,
                        transport,
                        status_name(status)
                    ));
                    return;
                }
                let inbound = self.inbound_requests.remove(&peer);
                let link = LinkState {
                    peer: peer.clone(),
                    transport,
                    direction: if inbound { "inbound" } else { "outbound" },
                    role: if inbound { "peripheral" } else { "central" },
                    authenticated: false,
                    encrypted,
                    mode: "active",
                    connected_at: Some(Instant::now()),
                };
                diagnostics::event(format!(
                    "bluetooth-link adapter={} peer={} handle=0x{handle:04x} transport={} direction={} role={} authenticated=false encrypted={} mode=active state=connected",
                    self.adapter, peer, transport, link.direction, link.role, encrypted
                ));
                self.links.insert(handle, link);
            }
            HciEvent::LeConnectionComplete {
                status,
                handle,
                peer,
                role,
                interval,
                latency,
                supervision_timeout,
            } => {
                if status != 0 {
                    diagnostics::error(format!(
                        "bluetooth-link adapter={} peer={} transport=le state=connect-failed status_code=0x{status:02x} status={}",
                        self.adapter,
                        peer,
                        status_name(status)
                    ));
                    return;
                }
                let direction = if role == "central" {
                    "outbound"
                } else {
                    "inbound"
                };
                diagnostics::event(format!(
                    "bluetooth-link adapter={} peer={} handle=0x{handle:04x} transport=le direction={direction} role={role} authenticated=false encrypted=false mode=active interval_units={interval} latency={latency} supervision_timeout_units={supervision_timeout} state=connected",
                    self.adapter, peer
                ));
                self.links.insert(
                    handle,
                    LinkState {
                        peer,
                        transport: "le",
                        direction,
                        role,
                        authenticated: false,
                        encrypted: false,
                        mode: "active",
                        connected_at: Some(Instant::now()),
                    },
                );
            }
            HciEvent::DisconnectionComplete {
                status,
                handle,
                reason,
            } => {
                let link = self.links.remove(&handle);
                let peer = link
                    .as_ref()
                    .map(|link| link.peer.as_str())
                    .unwrap_or("unknown");
                let transport = link
                    .as_ref()
                    .map(|link| link.transport)
                    .unwrap_or("unknown");
                let direction = link
                    .as_ref()
                    .map(|link| link.direction)
                    .unwrap_or("unknown");
                let role = link
                    .as_ref()
                    .map(|link| link.role)
                    .unwrap_or("unknown");
                let authenticated = optional_bool(link.as_ref().map(|link| link.authenticated));
                let encrypted = optional_bool(link.as_ref().map(|link| link.encrypted));
                let mode = link
                    .as_ref()
                    .map(|link| link.mode)
                    .unwrap_or("unknown");
                let duration_ms = link
                    .as_ref()
                    .and_then(|link| link.connected_at)
                    .map(|started| started.elapsed().as_millis().to_string())
                    .unwrap_or_else(|| "unknown".to_owned());
                diagnostics::event(format!(
                    "bluetooth-link adapter={} peer={} handle=0x{handle:04x} transport={} direction={} role={} authenticated={} encrypted={} mode={} state=disconnected duration_ms={} status_code=0x{status:02x} status={} reason_code=0x{reason:02x} reason={}",
                    self.adapter,
                    peer,
                    transport,
                    direction,
                    role,
                    authenticated,
                    encrypted,
                    mode,
                    duration_ms,
                    status_name(status),
                    status_name(reason)
                ));
            }
            HciEvent::AuthenticationComplete { status, handle } => {
                if let Some(link) = self.links.get_mut(&handle) {
                    link.authenticated = status == 0;
                }
                self.log_handle_status("authentication-complete", handle, status, "");
            }
            HciEvent::EncryptionChange {
                status,
                handle,
                enabled,
            } => {
                if let Some(link) = self.links.get_mut(&handle) {
                    link.encrypted = status == 0 && enabled;
                }
                self.log_handle_status(
                    "encryption-change",
                    handle,
                    status,
                    if enabled { " encrypted=true" } else { " encrypted=false" },
                );
            }
            HciEvent::EncryptionKeyRefreshComplete { status, handle } => {
                self.log_handle_status("encryption-key-refresh", handle, status, "");
                self.notify_link_fault("encryption-key-refresh", handle, status);
            }
            HciEvent::RoleChange { status, peer, role } => {
                if status == 0 {
                    for link in self.links.values_mut().filter(|link| link.peer == peer) {
                        link.role = role;
                    }
                }
                diagnostics::event(format!(
                    "bluetooth-link adapter={} peer={} state=role-change role={} status_code=0x{status:02x} status={}",
                    self.adapter,
                    peer,
                    role,
                    status_name(status)
                ));
            }
            HciEvent::ModeChange {
                status,
                handle,
                mode,
                interval,
            } => {
                if status == 0 {
                    if let Some(link) = self.links.get_mut(&handle) {
                        link.mode = mode;
                    }
                }
                self.log_handle_status(
                    "mode-change",
                    handle,
                    status,
                    &format!(" mode={mode} interval_slots={interval}"),
                );
            }
            HciEvent::LeConnectionUpdate {
                status,
                handle,
                interval,
                latency,
                supervision_timeout,
            } => self.log_handle_status(
                "le-connection-update",
                handle,
                status,
                &format!(
                    " interval_units={interval} latency={latency} supervision_timeout_units={supervision_timeout}"
                ),
            ),
            HciEvent::HardwareError { code } => diagnostics::error(format!(
                "bluetooth-controller adapter={} state=hardware-error error_code=0x{code:02x}",
                self.adapter
            )),
            HciEvent::DataBufferOverflow { transport } => diagnostics::error(format!(
                "bluetooth-controller adapter={} state=data-buffer-overflow transport={transport}",
                self.adapter
            )),
        }
    }

    fn notify_link_fault(&self, event: &'static str, handle: u16, status: u8) {
        if status == 0 {
            return;
        }
        let Some(link) = self.links.get(&handle) else {
            return;
        };
        if link.transport != "bredr-acl" {
            return;
        }
        let _ = self.link_faults.send(LinkFault {
            peer: link.peer.clone(),
            handle,
            event,
            status,
        });
    }

    fn log_handle_status(&self, event: &str, handle: u16, status: u8, extra: &str) {
        let peer = self
            .links
            .get(&handle)
            .map(|link| link.peer.as_str())
            .unwrap_or("unknown");
        diagnostics::event(format!(
            "bluetooth-link adapter={} peer={} handle=0x{handle:04x} state={event} status_code=0x{status:02x} status={}{}",
            self.adapter,
            peer,
            status_name(status),
            extra
        ));
    }
}

pub fn connection_snapshot(adapter: &str, peer: &str) -> io::Result<Option<ConnectionSnapshot>> {
    let index = adapter_index(adapter)?;
    let socket = open_raw_socket()?;
    let connections = connection_list(socket.as_raw_fd(), index)?;
    Ok(snapshot_for_peer(&connections, peer))
}

pub fn start(adapter: &str) -> Monitor {
    let (link_faults_tx, link_faults_rx) = mpsc::unbounded_channel();
    let index = match adapter_index(adapter) {
        Ok(index) => index,
        Err(error) => {
            diagnostics::error(format!(
                "bluetooth-monitor adapter={adapter} state=unavailable error={error:?}"
            ));
            return Monitor {
                link_faults: link_faults_rx,
            };
        }
    };
    let adapter = adapter.to_owned();
    let initial = open_monitor(index);
    if let Err(error) = thread::Builder::new()
        .name(format!("hci-monitor-{index}"))
        .spawn(move || monitor_forever(adapter, index, initial, link_faults_tx))
    {
        diagnostics::error(format!(
            "bluetooth-monitor adapter=hci{index} state=unavailable error={error:?}"
        ));
    }
    Monitor {
        link_faults: link_faults_rx,
    }
}

fn monitor_forever(
    adapter: String,
    index: u16,
    mut monitor: io::Result<(OwnedFd, Vec<HciConnectionInfo>)>,
    link_faults: mpsc::UnboundedSender<LinkFault>,
) {
    loop {
        match monitor {
            Ok((socket, connections)) => {
                let mut state = MonitorState::new(adapter.clone(), link_faults.clone());
                state.seed(&connections);
                diagnostics::event(format!(
                    "bluetooth-monitor adapter={} state=active seeded_links={} source=raw-hci-events",
                    adapter,
                    connections.len()
                ));
                if let Err(error) = receive_events(&socket, &mut state) {
                    diagnostics::error(format!(
                        "bluetooth-monitor adapter={} state=retry error={error:?}",
                        adapter
                    ));
                }
            }
            Err(error) => diagnostics::error(format!(
                "bluetooth-monitor adapter={} state=retry error={error:?}",
                adapter
            )),
        }
        thread::sleep(Duration::from_secs(1));
        monitor = open_monitor(index);
    }
}

fn adapter_index(adapter: &str) -> io::Result<u16> {
    adapter
        .strip_prefix("hci")
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid HCI adapter name"))
}

fn open_raw_socket() -> io::Result<OwnedFd> {
    let raw_fd = unsafe {
        libc::socket(
            AF_BLUETOOTH,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            BTPROTO_HCI,
        )
    };
    if raw_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(raw_fd) })
}

fn snapshot_for_peer(connections: &[HciConnectionInfo], peer: &str) -> Option<ConnectionSnapshot> {
    connections
        .iter()
        .find(|connection| {
            connection.link_type == 0x01
                && format_address(connection.address.bytes).eq_ignore_ascii_case(peer)
        })
        .map(|connection| ConnectionSnapshot {
            handle: connection.handle,
            role: if connection.link_mode & HCI_LM_CENTRAL != 0 {
                ConnectionRole::Central
            } else {
                ConnectionRole::Peripheral
            },
            authenticated: connection.link_mode & HCI_LM_AUTHENTICATED != 0,
            encrypted: connection.link_mode & HCI_LM_ENCRYPTED != 0,
        })
}

fn open_monitor(index: u16) -> io::Result<(OwnedFd, Vec<HciConnectionInfo>)> {
    let socket = open_raw_socket()?;

    let mut filter = HciFilter {
        type_mask: 1_u32 << HCI_EVENT_PKT,
        ..Default::default()
    };
    for event in [
        EVT_CONNECTION_COMPLETE,
        EVT_CONNECTION_REQUEST,
        EVT_DISCONNECTION_COMPLETE,
        EVT_AUTHENTICATION_COMPLETE,
        EVT_ENCRYPTION_CHANGE,
        EVT_HARDWARE_ERROR,
        EVT_ROLE_CHANGE,
        EVT_MODE_CHANGE,
        EVT_DATA_BUFFER_OVERFLOW,
        EVT_ENCRYPTION_KEY_REFRESH_COMPLETE,
        EVT_LE_META,
    ] {
        filter.event_mask[usize::from(event >> 5)] |= 1_u32 << (event & 31);
    }
    let result = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            SOL_HCI,
            HCI_FILTER,
            std::ptr::from_ref(&filter).cast(),
            size_of::<HciFilter>() as libc::socklen_t,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }

    let address = SockAddrHci {
        family: AF_BLUETOOTH as libc::sa_family_t,
        device: index,
        channel: HCI_CHANNEL_RAW,
    };
    let result = unsafe {
        libc::bind(
            socket.as_raw_fd(),
            std::ptr::from_ref(&address).cast(),
            size_of::<SockAddrHci>() as libc::socklen_t,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }

    let connections = connection_list(socket.as_raw_fd(), index)?;
    Ok((socket, connections))
}

fn connection_list(fd: libc::c_int, index: u16) -> io::Result<Vec<HciConnectionInfo>> {
    let mut request = HciConnectionList::new(index);
    let result = unsafe { libc::ioctl(fd, HCIGETCONNLIST, std::ptr::from_mut(&mut request)) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    let count = usize::from(request.connection_count).min(MAX_CONNECTIONS);
    Ok(request.connections[..count].to_vec())
}

fn receive_events(socket: &OwnedFd, state: &mut MonitorState) -> io::Result<()> {
    let mut buffer = [0_u8; 1024];
    loop {
        let length = unsafe {
            libc::recv(
                socket.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                0,
            )
        };
        if length < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if length == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "raw HCI event socket closed",
            ));
        }
        match parse_event(&buffer[..length as usize]) {
            Ok(Some(event)) => state.apply(event),
            Ok(None) => {}
            Err(error) => diagnostics::error(format!(
                "bluetooth-monitor adapter={} state=malformed-event error={error}",
                state.adapter
            )),
        }
    }
}

fn parse_event(packet: &[u8]) -> Result<Option<HciEvent>, &'static str> {
    if packet.len() < 3 {
        return Err("short HCI event header");
    }
    if packet[0] != HCI_EVENT_PKT {
        return Ok(None);
    }
    let event = packet[1];
    let parameter_length = usize::from(packet[2]);
    if packet.len() < 3 + parameter_length {
        return Err("truncated HCI event parameters");
    }
    let parameters = &packet[3..3 + parameter_length];
    match event {
        EVT_CONNECTION_COMPLETE => {
            require_len(parameters, 11)?;
            Ok(Some(HciEvent::ConnectionComplete {
                status: parameters[0],
                handle: read_u16(parameters, 1),
                peer: format_address(parameters[3..9].try_into().unwrap()),
                transport: transport_name(parameters[9]),
                encrypted: parameters[10] != 0,
            }))
        }
        EVT_CONNECTION_REQUEST => {
            require_len(parameters, 10)?;
            Ok(Some(HciEvent::ConnectionRequest {
                peer: format_address(parameters[..6].try_into().unwrap()),
                transport: transport_name(parameters[9]),
            }))
        }
        EVT_DISCONNECTION_COMPLETE => {
            require_len(parameters, 4)?;
            Ok(Some(HciEvent::DisconnectionComplete {
                status: parameters[0],
                handle: read_u16(parameters, 1),
                reason: parameters[3],
            }))
        }
        EVT_AUTHENTICATION_COMPLETE => {
            require_len(parameters, 3)?;
            Ok(Some(HciEvent::AuthenticationComplete {
                status: parameters[0],
                handle: read_u16(parameters, 1),
            }))
        }
        EVT_ENCRYPTION_CHANGE => {
            require_len(parameters, 4)?;
            Ok(Some(HciEvent::EncryptionChange {
                status: parameters[0],
                handle: read_u16(parameters, 1),
                enabled: parameters[3] != 0,
            }))
        }
        EVT_ENCRYPTION_KEY_REFRESH_COMPLETE => {
            require_len(parameters, 3)?;
            Ok(Some(HciEvent::EncryptionKeyRefreshComplete {
                status: parameters[0],
                handle: read_u16(parameters, 1),
            }))
        }
        EVT_ROLE_CHANGE => {
            require_len(parameters, 8)?;
            Ok(Some(HciEvent::RoleChange {
                status: parameters[0],
                peer: format_address(parameters[1..7].try_into().unwrap()),
                role: role_name(parameters[7]),
            }))
        }
        EVT_MODE_CHANGE => {
            require_len(parameters, 6)?;
            Ok(Some(HciEvent::ModeChange {
                status: parameters[0],
                handle: read_u16(parameters, 1),
                mode: mode_name(parameters[3]),
                interval: read_u16(parameters, 4),
            }))
        }
        EVT_HARDWARE_ERROR => {
            require_len(parameters, 1)?;
            Ok(Some(HciEvent::HardwareError {
                code: parameters[0],
            }))
        }
        EVT_DATA_BUFFER_OVERFLOW => {
            require_len(parameters, 1)?;
            Ok(Some(HciEvent::DataBufferOverflow {
                transport: transport_name(parameters[0]),
            }))
        }
        EVT_LE_META => parse_le_event(parameters),
        _ => Ok(None),
    }
}

fn parse_le_event(parameters: &[u8]) -> Result<Option<HciEvent>, &'static str> {
    require_len(parameters, 1)?;
    match parameters[0] {
        LE_CONNECTION_COMPLETE
        | LE_ENHANCED_CONNECTION_COMPLETE
        | LE_ENHANCED_CONNECTION_COMPLETE_V2 => {
            require_len(parameters, 12)?;
            Ok(Some(HciEvent::LeConnectionComplete {
                status: parameters[1],
                handle: read_u16(parameters, 2),
                role: role_name(parameters[4]),
                peer: format_address(parameters[6..12].try_into().unwrap()),
                interval: if parameters.len() >= 16 {
                    read_u16(parameters, parameters.len() - 7)
                } else {
                    0
                },
                latency: if parameters.len() >= 16 {
                    read_u16(parameters, parameters.len() - 5)
                } else {
                    0
                },
                supervision_timeout: if parameters.len() >= 16 {
                    read_u16(parameters, parameters.len() - 3)
                } else {
                    0
                },
            }))
        }
        LE_CONNECTION_UPDATE_COMPLETE => {
            require_len(parameters, 10)?;
            Ok(Some(HciEvent::LeConnectionUpdate {
                status: parameters[1],
                handle: read_u16(parameters, 2),
                interval: read_u16(parameters, 4),
                latency: read_u16(parameters, 6),
                supervision_timeout: read_u16(parameters, 8),
            }))
        }
        _ => Ok(None),
    }
}

fn require_len(bytes: &[u8], minimum: usize) -> Result<(), &'static str> {
    if bytes.len() < minimum {
        Err("short HCI event parameters")
    } else {
        Ok(())
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn format_address(bytes: [u8; 6]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        bytes[5], bytes[4], bytes[3], bytes[2], bytes[1], bytes[0]
    )
}

fn transport_name(link_type: u8) -> &'static str {
    match link_type {
        0x00 => "sco",
        0x01 => "bredr-acl",
        0x02 => "esco",
        0x80 => "le",
        _ => "unknown",
    }
}

fn role_name(role: u8) -> &'static str {
    match role {
        0x00 => "central",
        0x01 => "peripheral",
        _ => "unknown",
    }
}

fn mode_name(mode: u8) -> &'static str {
    match mode {
        0x00 => "active",
        0x01 => "hold",
        0x02 => "sniff",
        0x03 => "park",
        _ => "unknown",
    }
}

fn optional_bool(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "unknown",
    }
}

fn status_name(status: u8) -> &'static str {
    match status {
        0x00 => "success",
        0x01 => "unknown-hci-command",
        0x02 => "unknown-connection-identifier",
        0x03 => "hardware-failure",
        0x04 => "page-timeout",
        0x05 => "authentication-failure",
        0x06 => "pin-or-key-missing",
        0x07 => "memory-capacity-exceeded",
        0x08 => "connection-timeout",
        0x09 => "connection-limit-exceeded",
        0x0a => "synchronous-connection-limit-exceeded",
        0x0b => "acl-connection-already-exists",
        0x0c => "command-disallowed",
        0x0d => "connection-rejected-limited-resources",
        0x0e => "connection-rejected-security",
        0x0f => "connection-rejected-unacceptable-address",
        0x10 => "connection-accept-timeout",
        0x11 => "unsupported-feature-or-parameter",
        0x12 => "invalid-hci-command-parameters",
        0x13 => "remote-user-terminated-connection",
        0x14 => "remote-device-low-resources",
        0x15 => "remote-device-power-off",
        0x16 => "local-host-terminated-connection",
        0x17 => "repeated-attempts",
        0x18 => "pairing-not-allowed",
        0x19 => "unknown-lmp-pdu",
        0x1a => "unsupported-remote-feature",
        0x1b => "sco-offset-rejected",
        0x1c => "sco-interval-rejected",
        0x1d => "sco-air-mode-rejected",
        0x1e => "invalid-lmp-or-ll-parameters",
        0x1f => "unspecified-error",
        0x20 => "unsupported-lmp-or-ll-parameter",
        0x21 => "role-change-not-allowed",
        0x22 => "lmp-or-ll-response-timeout",
        0x23 => "lmp-transaction-collision",
        0x24 => "lmp-pdu-not-allowed",
        0x25 => "encryption-mode-not-acceptable",
        0x26 => "link-key-cannot-be-changed",
        0x27 => "requested-qos-not-supported",
        0x28 => "instant-passed",
        0x29 => "unit-key-pairing-not-supported",
        0x2a => "different-transaction-collision",
        0x2c => "qos-unacceptable-parameter",
        0x2d => "qos-rejected",
        0x2e => "channel-classification-not-supported",
        0x2f => "insufficient-security",
        0x30 => "parameter-out-of-mandatory-range",
        0x32 => "role-switch-pending",
        0x34 => "reserved-slot-violation",
        0x35 => "role-switch-failed",
        0x36 => "extended-inquiry-response-too-large",
        0x37 => "secure-simple-pairing-not-supported-by-host",
        0x38 => "host-busy-pairing",
        0x39 => "connection-rejected-no-suitable-channel",
        0x3a => "controller-busy",
        0x3b => "unacceptable-connection-parameters",
        0x3c => "advertising-timeout",
        0x3d => "connection-terminated-mic-failure",
        0x3e => "connection-failed-to-be-established",
        0x3f => "mac-connection-failed",
        0x40 => "coarse-clock-adjustment-rejected",
        0x41 => "type0-submap-not-defined",
        0x42 => "unknown-advertising-identifier",
        0x43 => "limit-reached",
        0x44 => "operation-cancelled-by-host",
        0x45 => "packet-too-long",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_classic_connection_and_disconnect_events() {
        assert_eq!(
            parse_event(&[
                0x04, 0x03, 0x0b, 0x00, 0x02, 0x00, 0x56, 0x7f, 0x55, 0xdd, 0x5e, 0x68, 0x01, 0x01,
            ]),
            Ok(Some(HciEvent::ConnectionComplete {
                status: 0,
                handle: 2,
                peer: "68:5E:DD:55:7F:56".to_owned(),
                transport: "bredr-acl",
                encrypted: true,
            }))
        );
        assert_eq!(
            parse_event(&[0x04, 0x05, 0x04, 0x00, 0x02, 0x00, 0x13]),
            Ok(Some(HciEvent::DisconnectionComplete {
                status: 0,
                handle: 2,
                reason: 0x13,
            }))
        );
    }

    #[test]
    fn parses_role_mode_and_encryption_events() {
        assert_eq!(
            parse_event(&[0x04, 0x12, 0x08, 0x00, 0x56, 0x7f, 0x55, 0xdd, 0x5e, 0x68, 0x00,]),
            Ok(Some(HciEvent::RoleChange {
                status: 0,
                peer: "68:5E:DD:55:7F:56".to_owned(),
                role: "central",
            }))
        );
        assert_eq!(
            parse_event(&[0x04, 0x14, 0x06, 0x00, 0x03, 0x00, 0x02, 0x20, 0x00]),
            Ok(Some(HciEvent::ModeChange {
                status: 0,
                handle: 3,
                mode: "sniff",
                interval: 32,
            }))
        );
        assert_eq!(
            parse_event(&[0x04, 0x08, 0x04, 0x00, 0x03, 0x00, 0x01]),
            Ok(Some(HciEvent::EncryptionChange {
                status: 0,
                handle: 3,
                enabled: true,
            }))
        );
    }

    #[test]
    fn parses_le_connection_and_schedule_update() {
        assert_eq!(
            parse_event(&[
                0x04, 0x3e, 0x13, 0x01, 0x00, 0x40, 0x00, 0x00, 0x00, 0x35, 0xdd, 0xc4, 0x0c, 0x2c,
                0xcb, 0x0c, 0x00, 0x00, 0x00, 0xc8, 0x00, 0x00,
            ]),
            Ok(Some(HciEvent::LeConnectionComplete {
                status: 0,
                handle: 64,
                peer: "CB:2C:0C:C4:DD:35".to_owned(),
                role: "central",
                interval: 12,
                latency: 0,
                supervision_timeout: 200,
            }))
        );
        assert_eq!(
            parse_event(&[
                0x04, 0x3e, 0x0a, 0x03, 0x00, 0x40, 0x00, 0x18, 0x00, 0x00, 0x00, 0xc8, 0x00,
            ]),
            Ok(Some(HciEvent::LeConnectionUpdate {
                status: 0,
                handle: 64,
                interval: 24,
                latency: 0,
                supervision_timeout: 200,
            }))
        );
    }

    #[test]
    fn rejects_truncated_hci_events() {
        assert_eq!(
            parse_event(&[0x04, 0x05, 0x04, 0x00]),
            Err("truncated HCI event parameters")
        );
        assert_eq!(
            parse_event(&[0x04, 0x05, 0x01, 0x00]),
            Err("short HCI event parameters")
        );
    }

    #[test]
    fn names_disconnect_reasons_used_in_recovery() {
        assert_eq!(status_name(0x08), "connection-timeout");
        assert_eq!(status_name(0x13), "remote-user-terminated-connection");
        assert_eq!(status_name(0x16), "local-host-terminated-connection");
        assert_eq!(status_name(0x3d), "connection-terminated-mic-failure");
    }

    #[test]
    fn reports_failed_classic_key_refreshes_as_link_faults() {
        let (faults_tx, mut faults_rx) = mpsc::unbounded_channel();
        let mut state = MonitorState::new("hci1".to_owned(), faults_tx);
        state.seed(&[HciConnectionInfo {
            handle: 8,
            address: BdAddr {
                bytes: [0x9a, 0x96, 0x90, 0x2a, 0x81, 0x00],
            },
            link_type: 0x01,
            outbound: 1,
            state: 1,
            link_mode: HCI_LM_CENTRAL | HCI_LM_AUTHENTICATED | HCI_LM_ENCRYPTED,
        }]);

        state.apply(HciEvent::EncryptionKeyRefreshComplete {
            status: 0,
            handle: 8,
        });
        assert!(matches!(
            faults_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));

        state.apply(HciEvent::EncryptionKeyRefreshComplete {
            status: 0x22,
            handle: 8,
        });
        assert_eq!(
            faults_rx.try_recv(),
            Ok(LinkFault {
                peer: "00:81:2A:90:96:9A".to_owned(),
                handle: 8,
                event: "encryption-key-refresh",
                status: 0x22,
            })
        );
    }

    #[test]
    fn snapshots_kernel_role_and_security_for_a_classic_peer() {
        let connections = [HciConnectionInfo {
            handle: 9,
            address: BdAddr {
                bytes: [0x56, 0x7f, 0x55, 0xdd, 0x5e, 0x68],
            },
            link_type: 0x01,
            outbound: 1,
            state: 1,
            link_mode: HCI_LM_CENTRAL | HCI_LM_AUTHENTICATED | HCI_LM_ENCRYPTED,
        }];

        assert_eq!(
            snapshot_for_peer(&connections, "68:5e:dd:55:7f:56"),
            Some(ConnectionSnapshot {
                handle: 9,
                role: ConnectionRole::Central,
                authenticated: true,
                encrypted: true,
            })
        );
        assert_eq!(snapshot_for_peer(&connections, "00:00:00:00:00:00"), None);
    }

    #[test]
    fn kernel_connection_layout_matches_linux_hci_abi() {
        assert_eq!(size_of::<HciConnectionInfo>(), 16);
        assert_eq!(size_of::<HciConnectionList>(), 4 + 16 * MAX_CONNECTIONS);
        assert_eq!(HCIGETCONNLIST, 0x8004_48d4);
    }
}

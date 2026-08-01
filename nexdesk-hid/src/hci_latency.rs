use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
    mem::size_of,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    thread,
    time::{Duration, Instant},
};

use tokio::sync::mpsc;

use crate::{diagnostics, hci_monitor};

const AF_BLUETOOTH: libc::c_int = 31;
const BTPROTO_HCI: libc::c_int = 1;
const HCI_CHANNEL_MONITOR: u16 = 2;
const HCI_DEVICE_NONE: u16 = u16::MAX;
const MONITOR_OPCODE_EVENT: u16 = 3;
const MONITOR_OPCODE_ACL_TX: u16 = 4;
const EVT_CONNECTION_COMPLETE: u8 = 0x03;
const EVT_DISCONNECTION_COMPLETE: u8 = 0x05;
const EVT_NUMBER_COMPLETED_PACKETS: u8 = 0x13;
const CLASSIC_ACL_LINK: u8 = 0x01;
const HCI_HANDLE_MASK: u16 = 0x0fff;
const SAMPLE_CHANNEL_CAPACITY: usize = 1024;
const TELEMETRY_REPORT_INTERVAL: u64 = 256;
const FORWARDED_REPORT_MAX_AGE: Duration = Duration::from_secs(5);
const FORWARDED_REPORT_LIMIT: usize = 2048;
const PENDING_PACKET_LIMIT: usize = 4096;

#[repr(C)]
struct SockAddrHci {
    family: libc::sa_family_t,
    device: u16,
    channel: u16,
}

#[derive(Clone, Debug)]
pub struct CompletionSample {
    pub peer: String,
    pub source_to_tx: Duration,
    pub tx_to_completion: Duration,
    pub source_to_completion: Duration,
}

#[derive(Clone)]
pub struct ForwardedReportRegistration {
    sender: mpsc::UnboundedSender<ForwardedReport>,
}

impl ForwardedReportRegistration {
    pub fn register(&self, peer: &str, report: &[u8], source_received_at: Instant) -> bool {
        self.sender
            .send(ForwardedReport {
                peer: peer.to_owned(),
                report: report.to_vec(),
                source_received_at,
            })
            .is_ok()
    }
}

pub struct CompletionMonitor {
    pub samples: mpsc::Receiver<CompletionSample>,
    pub forwarded_reports: ForwardedReportRegistration,
}

#[derive(Debug)]
struct ForwardedReport {
    peer: String,
    report: Vec<u8>,
    source_received_at: Instant,
}

#[derive(Debug)]
struct PendingPacket {
    transmitted_at: Instant,
    source_received_at: Option<Instant>,
}

#[derive(Default)]
struct LatencyStats {
    completed_reports: u64,
    source_to_tx_us: Vec<u64>,
    tx_to_completion_us: Vec<u64>,
    source_to_completion_us: Vec<u64>,
}

impl LatencyStats {
    fn record(&mut self, sample: &CompletionSample) {
        self.completed_reports += 1;
        self.source_to_tx_us.push(duration_us(sample.source_to_tx));
        self.tx_to_completion_us
            .push(duration_us(sample.tx_to_completion));
        self.source_to_completion_us
            .push(duration_us(sample.source_to_completion));
    }

    fn should_log(&self) -> bool {
        self.completed_reports == 1
            || self
                .completed_reports
                .is_multiple_of(TELEMETRY_REPORT_INTERVAL)
    }

    fn summary(&mut self) -> String {
        format!(
            "reports_completed={} latency_us source_to_tx_p50={} source_to_tx_p95={} tx_to_completion_p50={} tx_to_completion_p95={} total_p50={} total_p95={} total_p99={} total_max={}",
            self.completed_reports,
            percentile(&mut self.source_to_tx_us, 50),
            percentile(&mut self.source_to_tx_us, 95),
            percentile(&mut self.tx_to_completion_us, 50),
            percentile(&mut self.tx_to_completion_us, 95),
            percentile(&mut self.source_to_completion_us, 50),
            percentile(&mut self.source_to_completion_us, 95),
            percentile(&mut self.source_to_completion_us, 99),
            self.source_to_completion_us
                .iter()
                .copied()
                .max()
                .unwrap_or_default(),
        )
    }

    fn clear_window(&mut self) {
        self.source_to_tx_us.clear();
        self.tx_to_completion_us.clear();
        self.source_to_completion_us.clear();
    }
}

struct CompletionTracker {
    adapter: String,
    host_peers: BTreeSet<String>,
    peers_by_handle: BTreeMap<u16, String>,
    forwarded_reports: BTreeMap<(String, Vec<u8>), VecDeque<Instant>>,
    forwarded_report_count: usize,
    pending_by_handle: BTreeMap<u16, VecDeque<PendingPacket>>,
    stats_by_handle: BTreeMap<u16, LatencyStats>,
    samples: mpsc::Sender<CompletionSample>,
    dropped_samples: u64,
}

impl CompletionTracker {
    fn new(
        adapter: String,
        host_peers: BTreeSet<String>,
        samples: mpsc::Sender<CompletionSample>,
    ) -> Self {
        Self {
            adapter,
            host_peers,
            peers_by_handle: BTreeMap::new(),
            forwarded_reports: BTreeMap::new(),
            forwarded_report_count: 0,
            pending_by_handle: BTreeMap::new(),
            stats_by_handle: BTreeMap::new(),
            samples,
            dropped_samples: 0,
        }
    }

    fn seed(&mut self) {
        for peer in self.host_peers.clone() {
            match hci_monitor::connection_snapshot(&self.adapter, &peer) {
                Ok(Some(snapshot)) => {
                    self.peers_by_handle.insert(snapshot.handle, peer);
                }
                Ok(None) => {}
                Err(error) => diagnostics::error(format!(
                    "bluetooth-acl-monitor adapter={} peer={} state=seed-failed error={error:?}",
                    self.adapter, peer
                )),
            }
        }
    }

    fn register_forwarded_report(&mut self, forwarded: ForwardedReport, now: Instant) {
        if !self.host_peers.contains(&forwarded.peer)
            || !forwarded.report.starts_with(&[0xa1, 0x31])
        {
            return;
        }
        self.prune_forwarded_reports(now);
        self.forwarded_reports
            .entry((forwarded.peer, forwarded.report))
            .or_default()
            .push_back(forwarded.source_received_at);
        self.forwarded_report_count += 1;
        if self.forwarded_report_count > FORWARDED_REPORT_LIMIT {
            diagnostics::error(format!(
                "bluetooth-acl-monitor adapter={} state=forwarding-correlation-reset queued_reports={} limit={FORWARDED_REPORT_LIMIT}",
                self.adapter, self.forwarded_report_count
            ));
            self.forwarded_reports.clear();
            self.forwarded_report_count = 0;
        }
    }

    fn observe_acl_tx(&mut self, packet: AclPacket<'_>, now: Instant) {
        let Some(peer) = self.peers_by_handle.get(&packet.handle).cloned() else {
            return;
        };
        if !self.host_peers.contains(&peer) {
            return;
        }
        let source_received_at = native_trackpad_report(packet.payload)
            .and_then(|report| self.match_forwarded_report(&peer, report, now));
        let pending = self.pending_by_handle.entry(packet.handle).or_default();
        pending.push_back(PendingPacket {
            transmitted_at: now,
            source_received_at,
        });
        if pending.len() > PENDING_PACKET_LIMIT {
            diagnostics::error(format!(
                "bluetooth-acl-monitor adapter={} peer={} handle=0x{:04x} state=completion-correlation-reset pending_packets={} limit={PENDING_PACKET_LIMIT}",
                self.adapter,
                peer,
                packet.handle,
                pending.len()
            ));
            pending.clear();
            self.stats_by_handle.remove(&packet.handle);
        }
    }

    fn observe_completions(&mut self, handle: u16, count: u16, now: Instant) {
        let peer = self.peers_by_handle.get(&handle).cloned();
        let mut completed = Vec::new();
        if let Some(pending) = self.pending_by_handle.get_mut(&handle) {
            for _ in 0..count {
                let Some(packet) = pending.pop_front() else {
                    break;
                };
                let Some(source_received_at) = packet.source_received_at else {
                    continue;
                };
                completed.push(CompletionSample {
                    peer: peer.clone().unwrap_or_else(|| "unknown".to_owned()),
                    source_to_tx: packet
                        .transmitted_at
                        .saturating_duration_since(source_received_at),
                    tx_to_completion: now.saturating_duration_since(packet.transmitted_at),
                    source_to_completion: now.saturating_duration_since(source_received_at),
                });
            }
        }

        for sample in completed {
            let stats = self.stats_by_handle.entry(handle).or_default();
            stats.record(&sample);
            if stats.should_log() {
                let pending_packets = self
                    .pending_by_handle
                    .get(&handle)
                    .map(VecDeque::len)
                    .unwrap_or_default();
                diagnostics::event(format!(
                    "bluetooth-acl adapter={} peer={} handle=0x{handle:04x} {} pending_packets={pending_packets} state=measured",
                    self.adapter,
                    sample.peer,
                    stats.summary()
                ));
                stats.clear_window();
            }
            match self.samples.try_send(sample) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.dropped_samples += 1;
                    if self.dropped_samples == 1 || self.dropped_samples.is_multiple_of(256) {
                        diagnostics::error(format!(
                            "bluetooth-acl-monitor adapter={} state=sample-dropped cause=detector-channel-full dropped_samples={}",
                            self.adapter, self.dropped_samples
                        ));
                    }
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
    }

    fn observe_connection(&mut self, handle: u16, peer: String) {
        if self.host_peers.contains(&peer) {
            self.clear_forwarded_reports(&peer);
            self.peers_by_handle.insert(handle, peer);
            self.pending_by_handle.remove(&handle);
            self.stats_by_handle.remove(&handle);
        }
    }

    fn observe_disconnection(&mut self, handle: u16) {
        if let Some(peer) = self.peers_by_handle.remove(&handle) {
            self.clear_forwarded_reports(&peer);
        }
        self.pending_by_handle.remove(&handle);
        self.stats_by_handle.remove(&handle);
    }

    fn clear_forwarded_reports(&mut self, peer: &str) {
        self.forwarded_reports
            .retain(|(registered_peer, _), _| registered_peer != peer);
        self.forwarded_report_count = self.forwarded_reports.values().map(VecDeque::len).sum();
    }

    fn match_forwarded_report(
        &mut self,
        peer: &str,
        report: &[u8],
        now: Instant,
    ) -> Option<Instant> {
        self.prune_forwarded_reports(now);
        let key = (peer.to_owned(), report.to_vec());
        let queue = self.forwarded_reports.get_mut(&key)?;
        let received_at = queue.pop_front();
        if received_at.is_some() {
            self.forwarded_report_count = self.forwarded_report_count.saturating_sub(1);
        }
        if queue.is_empty() {
            self.forwarded_reports.remove(&key);
        }
        received_at
    }

    fn prune_forwarded_reports(&mut self, now: Instant) {
        let cutoff = now.checked_sub(FORWARDED_REPORT_MAX_AGE).unwrap_or(now);
        self.forwarded_reports.retain(|_, reports| {
            while reports
                .front()
                .is_some_and(|received_at| *received_at < cutoff)
            {
                reports.pop_front();
                self.forwarded_report_count = self.forwarded_report_count.saturating_sub(1);
            }
            !reports.is_empty()
        });
    }
}

#[derive(Clone, Copy, Debug)]
struct AclPacket<'a> {
    handle: u16,
    payload: &'a [u8],
}

pub fn start(adapter: &str, host_peers: Vec<String>) -> CompletionMonitor {
    let (samples_tx, samples_rx) = mpsc::channel(SAMPLE_CHANNEL_CAPACITY);
    let (forwarded_tx, forwarded_rx) = mpsc::unbounded_channel();
    let adapter = adapter.to_owned();
    let thread_adapter = adapter.clone();
    let initial = open_monitor_socket();
    if let Err(error) = thread::Builder::new()
        .name(format!("hci-latency-{adapter}"))
        .spawn(move || {
            monitor_forever(
                thread_adapter,
                host_peers.into_iter().collect(),
                samples_tx,
                forwarded_rx,
                initial,
            )
        })
    {
        diagnostics::error(format!(
            "bluetooth-acl-monitor adapter={adapter} state=unavailable error={error:?}"
        ));
    }
    CompletionMonitor {
        samples: samples_rx,
        forwarded_reports: ForwardedReportRegistration {
            sender: forwarded_tx,
        },
    }
}

fn monitor_forever(
    adapter: String,
    host_peers: BTreeSet<String>,
    samples: mpsc::Sender<CompletionSample>,
    mut forwarded_reports: mpsc::UnboundedReceiver<ForwardedReport>,
    mut monitor: io::Result<OwnedFd>,
) {
    let index = match adapter_index(&adapter) {
        Ok(index) => index,
        Err(error) => {
            diagnostics::error(format!(
                "bluetooth-acl-monitor adapter={adapter} state=unavailable error={error:?}"
            ));
            return;
        }
    };
    loop {
        match monitor {
            Ok(socket) => {
                let mut tracker =
                    CompletionTracker::new(adapter.clone(), host_peers.clone(), samples.clone());
                tracker.seed();
                diagnostics::event(format!(
                    "bluetooth-acl-monitor adapter={adapter} state=active source=hci-monitor-channel"
                ));
                if let Err(error) =
                    receive_monitor_packets(&socket, index, &mut tracker, &mut forwarded_reports)
                {
                    diagnostics::error(format!(
                        "bluetooth-acl-monitor adapter={adapter} state=retry error={error:?}"
                    ));
                }
            }
            Err(error) => diagnostics::error(format!(
                "bluetooth-acl-monitor adapter={adapter} state=retry error={error:?}"
            )),
        }
        thread::sleep(Duration::from_secs(1));
        monitor = open_monitor_socket();
    }
}

fn open_monitor_socket() -> io::Result<OwnedFd> {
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
    let socket = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let receive_bytes: libc::c_int = 4 * 1024 * 1024;
    let result = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            std::ptr::from_ref(&receive_bytes).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    let address = SockAddrHci {
        family: AF_BLUETOOTH as libc::sa_family_t,
        device: HCI_DEVICE_NONE,
        channel: HCI_CHANNEL_MONITOR,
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
    Ok(socket)
}

fn receive_monitor_packets(
    socket: &OwnedFd,
    adapter_index: u16,
    tracker: &mut CompletionTracker,
    forwarded_reports: &mut mpsc::UnboundedReceiver<ForwardedReport>,
) -> io::Result<()> {
    let mut buffer = [0_u8; 4096];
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
                "HCI monitor channel closed",
            ));
        }
        let now = Instant::now();
        while let Ok(forwarded) = forwarded_reports.try_recv() {
            tracker.register_forwarded_report(forwarded, now);
        }
        let packet = &buffer[..length as usize];
        let (opcode, index, data) = match parse_monitor_packet(packet) {
            Ok(record) => record,
            Err(error) => {
                diagnostics::error(format!(
                    "bluetooth-acl-monitor adapter={} state=malformed-packet error={error}",
                    tracker.adapter
                ));
                continue;
            }
        };
        if index != adapter_index {
            continue;
        }
        match opcode {
            MONITOR_OPCODE_ACL_TX => match parse_acl_packet(data) {
                Ok(packet) => tracker.observe_acl_tx(packet, now),
                Err(error) => diagnostics::error(format!(
                    "bluetooth-acl-monitor adapter={} direction=tx state=malformed-acl error={error}",
                    tracker.adapter
                )),
            },
            MONITOR_OPCODE_EVENT => observe_event(data, tracker, now),
            _ => {}
        }
    }
}

fn parse_monitor_packet(packet: &[u8]) -> Result<(u16, u16, &[u8]), &'static str> {
    if packet.len() < 6 {
        return Err("short monitor header");
    }
    let opcode = read_u16(packet, 0);
    let index = read_u16(packet, 2);
    let payload_length = usize::from(read_u16(packet, 4));
    if packet.len() < 6 + payload_length {
        return Err("truncated monitor payload");
    }
    Ok((opcode, index, &packet[6..6 + payload_length]))
}

fn parse_acl_packet(data: &[u8]) -> Result<AclPacket<'_>, &'static str> {
    if data.len() < 4 {
        return Err("short ACL header");
    }
    let handle = read_u16(data, 0) & HCI_HANDLE_MASK;
    let data_length = usize::from(read_u16(data, 2));
    if data.len() < 4 + data_length {
        return Err("truncated ACL payload");
    }
    Ok(AclPacket {
        handle,
        payload: &data[4..4 + data_length],
    })
}

fn native_trackpad_report(acl_payload: &[u8]) -> Option<&[u8]> {
    if acl_payload.len() < 6 {
        return None;
    }
    let l2cap_length = usize::from(read_u16(acl_payload, 0));
    if acl_payload.len() < 4 + l2cap_length {
        return None;
    }
    let payload = &acl_payload[4..4 + l2cap_length];
    payload.starts_with(&[0xa1, 0x31]).then_some(payload)
}

fn observe_event(data: &[u8], tracker: &mut CompletionTracker, now: Instant) {
    if data.len() < 2 {
        return;
    }
    let parameter_length = usize::from(data[1]);
    if data.len() < 2 + parameter_length {
        return;
    }
    let parameters = &data[2..2 + parameter_length];
    match data[0] {
        EVT_CONNECTION_COMPLETE
            if parameters.len() >= 11
                && parameters[0] == 0
                && parameters[9] == CLASSIC_ACL_LINK =>
        {
            tracker.observe_connection(
                read_u16(parameters, 1),
                format_address(parameters[3..9].try_into().unwrap()),
            );
        }
        EVT_DISCONNECTION_COMPLETE if parameters.len() >= 4 && parameters[0] == 0 => {
            tracker.observe_disconnection(read_u16(parameters, 1));
        }
        EVT_NUMBER_COMPLETED_PACKETS => {
            for (handle, count) in parse_completed_packets(parameters) {
                tracker.observe_completions(handle, count, now);
            }
        }
        _ => {}
    }
}

fn parse_completed_packets(parameters: &[u8]) -> Vec<(u16, u16)> {
    let Some(&handle_count) = parameters.first() else {
        return Vec::new();
    };
    let mut completed = Vec::with_capacity(usize::from(handle_count));
    for offset in (1..parameters.len())
        .step_by(4)
        .take(usize::from(handle_count))
    {
        if parameters.len() < offset + 4 {
            break;
        }
        completed.push((
            read_u16(parameters, offset) & HCI_HANDLE_MASK,
            read_u16(parameters, offset + 2),
        ));
    }
    completed
}

fn adapter_index(adapter: &str) -> io::Result<u16> {
    adapter
        .strip_prefix("hci")
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid HCI adapter name"))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor_packet(opcode: u16, index: u16, data: &[u8]) -> Vec<u8> {
        let mut packet = Vec::new();
        packet.extend_from_slice(&opcode.to_le_bytes());
        packet.extend_from_slice(&index.to_le_bytes());
        packet.extend_from_slice(&(data.len() as u16).to_le_bytes());
        packet.extend_from_slice(data);
        packet
    }

    fn acl_packet(handle: u16, hid_payload: &[u8]) -> Vec<u8> {
        let mut l2cap = Vec::new();
        l2cap.extend_from_slice(&(hid_payload.len() as u16).to_le_bytes());
        l2cap.extend_from_slice(&0x0040_u16.to_le_bytes());
        l2cap.extend_from_slice(hid_payload);
        let mut acl = Vec::new();
        acl.extend_from_slice(&handle.to_le_bytes());
        acl.extend_from_slice(&(l2cap.len() as u16).to_le_bytes());
        acl.extend_from_slice(&l2cap);
        acl
    }

    fn tracker() -> (CompletionTracker, mpsc::Receiver<CompletionSample>) {
        let (tx, rx) = mpsc::channel(16);
        let mut tracker = CompletionTracker::new(
            "hci1".to_owned(),
            ["68:5E:DD:55:7F:56".to_owned()].into_iter().collect(),
            tx,
        );
        tracker.observe_connection(3, "68:5E:DD:55:7F:56".to_owned());
        (tracker, rx)
    }

    #[test]
    fn parses_monitor_and_acl_headers() {
        let acl = acl_packet(3, &[0xa1, 0x31, 0x01, 0x02]);
        let monitor = monitor_packet(MONITOR_OPCODE_ACL_TX, 1, &acl);
        let (opcode, index, data) = parse_monitor_packet(&monitor).unwrap();
        assert_eq!(opcode, MONITOR_OPCODE_ACL_TX);
        assert_eq!(index, 1);
        let parsed = parse_acl_packet(data).unwrap();
        assert_eq!(parsed.handle, 3);
        assert_eq!(
            native_trackpad_report(parsed.payload),
            Some(&[0xa1, 0x31, 0x01, 0x02][..])
        );
    }

    #[test]
    fn correlates_forwarded_report_through_unrelated_acl_completion() {
        let (mut tracker, mut samples) = tracker();
        let started = Instant::now();
        tracker.register_forwarded_report(
            ForwardedReport {
                peer: "68:5E:DD:55:7F:56".to_owned(),
                report: vec![0xa1, 0x31, 0x44],
                source_received_at: started,
            },
            started,
        );

        let unrelated_bytes = acl_packet(3, &[0x00]);
        let unrelated = parse_acl_packet(&unrelated_bytes).unwrap();
        tracker.observe_acl_tx(unrelated, started + Duration::from_millis(5));
        let forwarded_bytes = acl_packet(3, &[0xa1, 0x31, 0x44]);
        let forwarded = parse_acl_packet(&forwarded_bytes).unwrap();
        tracker.observe_acl_tx(forwarded, started + Duration::from_millis(10));
        tracker.observe_completions(3, 2, started + Duration::from_millis(40));

        let sample = samples.try_recv().unwrap();
        assert_eq!(sample.peer, "68:5E:DD:55:7F:56");
        assert_eq!(sample.source_to_tx, Duration::from_millis(10));
        assert_eq!(sample.tx_to_completion, Duration::from_millis(30));
        assert_eq!(sample.source_to_completion, Duration::from_millis(40));
        assert!(samples.try_recv().is_err());
    }

    #[test]
    fn ignored_source_frames_do_not_skew_a_later_forwarded_match() {
        let (mut tracker, mut samples) = tracker();
        let started = Instant::now();
        tracker.register_forwarded_report(
            ForwardedReport {
                peer: "68:5E:DD:55:7F:56".to_owned(),
                report: vec![0xa1, 0x31, 0x44],
                source_received_at: started + Duration::from_millis(20),
            },
            started + Duration::from_millis(20),
        );
        let forwarded_bytes = acl_packet(3, &[0xa1, 0x31, 0x44]);
        tracker.observe_acl_tx(
            parse_acl_packet(&forwarded_bytes).unwrap(),
            started + Duration::from_millis(30),
        );
        tracker.observe_completions(3, 1, started + Duration::from_millis(40));

        let sample = samples.try_recv().unwrap();
        assert_eq!(sample.source_to_tx, Duration::from_millis(10));
        assert_eq!(sample.source_to_completion, Duration::from_millis(20));
    }

    #[test]
    fn does_not_measure_unregistered_synthetic_release() {
        let (mut tracker, mut samples) = tracker();
        let started = Instant::now();
        let release_bytes = acl_packet(3, &[0xa1, 0x31, 0, 0, 0]);
        let release = parse_acl_packet(&release_bytes).unwrap();
        tracker.observe_acl_tx(release, started);
        tracker.observe_completions(3, 1, started + Duration::from_millis(20));
        assert!(samples.try_recv().is_err());
    }

    #[test]
    fn registered_reports_do_not_cross_a_host_reconnect() {
        let (mut tracker, mut samples) = tracker();
        let started = Instant::now();
        tracker.register_forwarded_report(
            ForwardedReport {
                peer: "68:5E:DD:55:7F:56".to_owned(),
                report: vec![0xa1, 0x31, 0x44],
                source_received_at: started,
            },
            started,
        );
        tracker.observe_disconnection(3);
        tracker.observe_connection(4, "68:5E:DD:55:7F:56".to_owned());
        let forwarded_bytes = acl_packet(4, &[0xa1, 0x31, 0x44]);
        tracker.observe_acl_tx(
            parse_acl_packet(&forwarded_bytes).unwrap(),
            started + Duration::from_millis(10),
        );
        tracker.observe_completions(4, 1, started + Duration::from_millis(20));
        assert!(samples.try_recv().is_err());
    }

    #[test]
    fn parses_multi_handle_completion_event() {
        assert_eq!(
            parse_completed_packets(&[2, 3, 0, 2, 0, 12, 0, 1, 0]),
            vec![(3, 2), (12, 1)]
        );
    }

    #[test]
    fn rejects_truncated_monitor_records() {
        assert_eq!(parse_monitor_packet(&[0; 5]), Err("short monitor header"));
        assert_eq!(
            parse_monitor_packet(&[4, 0, 1, 0, 8, 0, 0]),
            Err("truncated monitor payload")
        );
        assert!(matches!(parse_acl_packet(&[0; 3]), Err("short ACL header")));
    }
}

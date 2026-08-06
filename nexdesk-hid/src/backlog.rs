use std::{collections::BTreeMap, time::Duration};

use crate::hci_latency::CompletionSample;

const WINDOW_REPORTS: usize = 64;
const SEVERE_P95: Duration = Duration::from_millis(120);
const REQUIRED_SEVERE_WINDOWS: u8 = 4;
const STARTUP_GRACE: Duration = Duration::from_secs(30);
const SAMPLE_GAP_RESET: Duration = Duration::from_secs(2);
const INCIDENT_COOLDOWN: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowMetrics {
    pub peer: String,
    pub samples: usize,
    pub p50: Duration,
    pub p95: Duration,
    pub p99: Duration,
    pub maximum: Duration,
    pub consecutive_severe_windows: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Assessment {
    Suspected(WindowMetrics),
    Cleared(WindowMetrics),
    Detected(WindowMetrics),
}

#[derive(Default)]
struct PeerState {
    samples_us: Vec<u64>,
    last_sample_at: Option<Duration>,
    consecutive_severe_windows: u8,
    cooldown_until: Option<Duration>,
}

pub struct Detector {
    started_at: Duration,
    selected_peer: Option<String>,
    peers: BTreeMap<String, PeerState>,
}

impl Detector {
    pub fn new(now: Duration) -> Self {
        Self {
            started_at: now,
            selected_peer: None,
            peers: BTreeMap::new(),
        }
    }

    pub fn observe(
        &mut self,
        sample: &CompletionSample,
        selected_peer: &str,
        now: Duration,
    ) -> Option<Assessment> {
        self.update_selection(selected_peer);
        if sample.peer != selected_peer || now.saturating_sub(self.started_at) < STARTUP_GRACE {
            return None;
        }

        let state = self.peers.entry(sample.peer.clone()).or_default();
        if state
            .last_sample_at
            .is_some_and(|last| now.saturating_sub(last) > SAMPLE_GAP_RESET)
        {
            state.samples_us.clear();
            state.consecutive_severe_windows = 0;
        }
        state.last_sample_at = Some(now);
        state
            .samples_us
            .push(duration_us(sample.source_to_completion));
        if state.samples_us.len() < WINDOW_REPORTS {
            return None;
        }

        let mut samples = std::mem::take(&mut state.samples_us);
        let p50 = percentile(&mut samples, 50);
        let p95 = percentile(&mut samples, 95);
        let p99 = percentile(&mut samples, 99);
        let maximum = samples.iter().copied().max().unwrap_or_default();
        let was_suspected = state.consecutive_severe_windows > 0;
        if p95 >= duration_us(SEVERE_P95) {
            state.consecutive_severe_windows = state.consecutive_severe_windows.saturating_add(1);
        } else {
            state.consecutive_severe_windows = 0;
        }

        let metrics = WindowMetrics {
            peer: sample.peer.clone(),
            samples: samples.len(),
            p50: Duration::from_micros(p50),
            p95: Duration::from_micros(p95),
            p99: Duration::from_micros(p99),
            maximum: Duration::from_micros(maximum),
            consecutive_severe_windows: state.consecutive_severe_windows,
        };

        if state.consecutive_severe_windows >= REQUIRED_SEVERE_WINDOWS {
            if state.cooldown_until.is_none_or(|until| now >= until) {
                state.cooldown_until = Some(now.saturating_add(INCIDENT_COOLDOWN));
                state.consecutive_severe_windows = 0;
                return Some(Assessment::Detected(metrics));
            }
            state.consecutive_severe_windows = 0;
            return None;
        }
        if state.consecutive_severe_windows > 0 {
            return Some(Assessment::Suspected(metrics));
        }
        was_suspected.then_some(Assessment::Cleared(metrics))
    }

    fn update_selection(&mut self, selected_peer: &str) {
        if self.selected_peer.as_deref() == Some(selected_peer) {
            return;
        }
        self.selected_peer = Some(selected_peer.to_owned());
        for state in self.peers.values_mut() {
            state.samples_us.clear();
            state.consecutive_severe_windows = 0;
            state.last_sample_at = None;
        }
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
    let rank = (percentile.min(100) * values.len()).div_ceil(100);
    values[rank.saturating_sub(1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: &str = "68:5E:DD:55:7F:56";
    const OMARCHY: &str = "E8:BF:B8:59:59:06";

    fn sample(peer: &str, total_ms: u64) -> CompletionSample {
        CompletionSample {
            peer: peer.to_owned(),
            source_to_tx: Duration::from_micros(20),
            tx_to_completion: Duration::from_millis(total_ms),
            source_to_completion: Duration::from_millis(total_ms),
        }
    }

    fn feed_window(
        detector: &mut Detector,
        peer: &str,
        selected: &str,
        total_ms: u64,
        mut now: Duration,
    ) -> (Option<Assessment>, Duration) {
        let mut result = None;
        for _ in 0..WINDOW_REPORTS {
            result = detector.observe(&sample(peer, total_ms), selected, now);
            now += Duration::from_millis(10);
        }
        (result, now)
    }

    #[test]
    fn requires_four_consecutive_severe_windows() {
        let mut detector = Detector::new(Duration::ZERO);
        let mut now = STARTUP_GRACE;
        for expected_windows in 1..REQUIRED_SEVERE_WINDOWS {
            let (assessment, next) = feed_window(&mut detector, MAC, MAC, 700, now);
            let Some(Assessment::Suspected(metrics)) = assessment else {
                panic!("expected a suspected backlog");
            };
            assert_eq!(metrics.consecutive_severe_windows, expected_windows);
            now = next;
        }

        let (detected, _) = feed_window(&mut detector, MAC, MAC, 700, now);
        let Some(Assessment::Detected(metrics)) = detected else {
            panic!("expected a detected backlog");
        };
        assert_eq!(metrics.peer, MAC);
        assert_eq!(metrics.p95, Duration::from_millis(700));
        assert_eq!(metrics.consecutive_severe_windows, REQUIRED_SEVERE_WINDOWS);
    }

    #[test]
    fn ignores_latency_below_the_user_visible_threshold() {
        let mut detector = Detector::new(Duration::ZERO);
        let (assessment, _) = feed_window(&mut detector, MAC, MAC, 119, STARTUP_GRACE);
        assert_eq!(assessment, None);
    }

    #[test]
    fn healthy_window_clears_a_suspicion() {
        let mut detector = Detector::new(Duration::ZERO);
        let (suspected, now) = feed_window(&mut detector, MAC, MAC, 500, STARTUP_GRACE);
        assert!(matches!(suspected, Some(Assessment::Suspected(_))));

        let (cleared, _) = feed_window(&mut detector, MAC, MAC, 80, now);
        assert!(matches!(cleared, Some(Assessment::Cleared(_))));
    }

    #[test]
    fn ignores_inactive_host_completions() {
        let mut detector = Detector::new(Duration::ZERO);
        let (assessment, _) = feed_window(&mut detector, MAC, OMARCHY, 900, STARTUP_GRACE);
        assert_eq!(assessment, None);
    }

    #[test]
    fn selection_change_resets_partial_and_suspect_windows() {
        let mut detector = Detector::new(Duration::ZERO);
        let mut now = STARTUP_GRACE;
        for _ in 0..WINDOW_REPORTS {
            let _ = detector.observe(&sample(MAC, 600), MAC, now);
            now += Duration::from_millis(10);
        }
        assert!(detector
            .observe(&sample(OMARCHY, 20), OMARCHY, now)
            .is_none());

        let (assessment, _) = feed_window(&mut detector, MAC, MAC, 100, now);
        assert!(!matches!(assessment, Some(Assessment::Detected(_))));
    }

    #[test]
    fn long_idle_gap_discards_a_partial_window() {
        let mut detector = Detector::new(Duration::ZERO);
        let mut now = STARTUP_GRACE;
        for _ in 0..32 {
            assert!(detector.observe(&sample(MAC, 700), MAC, now).is_none());
            now += Duration::from_millis(10);
        }
        now += SAMPLE_GAP_RESET + Duration::from_millis(1);
        let (assessment, _) = feed_window(&mut detector, MAC, MAC, 100, now);
        assert!(!matches!(assessment, Some(Assessment::Suspected(_))));
    }

    #[test]
    fn cooldown_prevents_recovery_loops() {
        let mut detector = Detector::new(Duration::ZERO);
        let mut now = STARTUP_GRACE;
        for _ in 1..REQUIRED_SEVERE_WINDOWS {
            (_, now) = feed_window(&mut detector, MAC, MAC, 700, now);
        }
        let (detected, mut now) = feed_window(&mut detector, MAC, MAC, 700, now);
        assert!(matches!(detected, Some(Assessment::Detected(_))));

        for _ in 1..REQUIRED_SEVERE_WINDOWS {
            (_, now) = feed_window(&mut detector, MAC, MAC, 700, now);
        }
        let (suppressed, _) = feed_window(&mut detector, MAC, MAC, 700, now);
        assert_eq!(suppressed, None);

        now += INCIDENT_COOLDOWN;
        for _ in 1..REQUIRED_SEVERE_WINDOWS {
            (_, now) = feed_window(&mut detector, MAC, MAC, 700, now);
        }
        let (detected_again, _) = feed_window(&mut detector, MAC, MAC, 700, now);
        assert!(matches!(detected_again, Some(Assessment::Detected(_))));
    }

    #[test]
    fn percentile_uses_nearest_rank() {
        let mut values = (1..=100).collect::<Vec<_>>();
        assert_eq!(percentile(&mut values, 50), 50);
        assert_eq!(percentile(&mut values, 95), 95);
    }
}

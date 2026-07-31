use std::{collections::HashMap, time::Duration};

use color_eyre::eyre::{bail, Result};

use crate::{
    calibration::{CalibrationProfile, CalibrationSet},
    vision::{HeadFeatures, HEAD_FEATURE_COUNT},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresenceTransition {
    None,
    EnteredIdle,
    BecameActive,
}

#[derive(Debug, Clone)]
pub struct PresenceTracker {
    last_present: Duration,
    idle_after: Duration,
    idle: bool,
}

impl PresenceTracker {
    pub fn new(idle_after: Duration) -> Self {
        Self {
            last_present: Duration::ZERO,
            idle_after,
            idle: false,
        }
    }

    pub fn observe(&mut self, present: bool, now: Duration) -> PresenceTransition {
        if present {
            self.last_present = now;
            return if std::mem::take(&mut self.idle) {
                PresenceTransition::BecameActive
            } else {
                PresenceTransition::None
            };
        }
        if !self.idle && now.saturating_sub(self.last_present) >= self.idle_after {
            self.idle = true;
            PresenceTransition::EnteredIdle
        } else {
            PresenceTransition::None
        }
    }

    pub fn is_idle(&self) -> bool {
        self.idle
    }
}

const FEATURE_SCALE_FLOORS: [f32; HEAD_FEATURE_COUNT] = [
    0.04, // nose_x
    0.05, // nose_y
    0.04, // mouth_x
    0.06, // mouth_y
    0.08, // roll_radians
    0.03, // face_center_x
    0.03, // face_center_y
    0.02, // face_width
    0.04, // gaze_horizontal
    0.08, // gaze_vertical
];

#[derive(Debug, Clone, PartialEq)]
pub struct Classification {
    pub label: String,
    pub distance: f32,
    pub margin: f32,
}

#[derive(Debug, Clone)]
pub struct AttentionClassifier {
    profiles: Vec<CalibrationProfile>,
    maximum_distance: f32,
    minimum_margin: f32,
}

impl AttentionClassifier {
    pub fn new(
        calibration: &CalibrationSet,
        maximum_distance: f32,
        minimum_margin: f32,
    ) -> Result<Self> {
        if calibration.profiles.is_empty() {
            bail!("attention tracking requires at least one calibration profile");
        }
        if !maximum_distance.is_finite() || maximum_distance <= 0.0 {
            bail!("maximum classification distance must be finite and greater than zero");
        }
        if !minimum_margin.is_finite() || minimum_margin < 0.0 {
            bail!("minimum classification margin must be finite and non-negative");
        }
        Ok(Self {
            profiles: calibration.profiles.clone(),
            maximum_distance,
            minimum_margin,
        })
    }

    pub fn classify(&self, features: HeadFeatures) -> Option<Classification> {
        let mut nearest_by_label = HashMap::<&str, f32>::new();
        for profile in &self.profiles {
            let distance = profile_distance(profile, features);
            nearest_by_label
                .entry(&profile.label)
                .and_modify(|nearest| *nearest = nearest.min(distance))
                .or_insert(distance);
        }
        let mut distances = nearest_by_label.into_iter().collect::<Vec<_>>();
        distances.sort_unstable_by(|left, right| left.1.total_cmp(&right.1));
        let (label, distance) = distances[0];
        if !distance.is_finite() || distance > self.maximum_distance {
            return None;
        }
        let runner_up_distance = distances
            .get(1)
            .map_or(self.maximum_distance, |(_, distance)| *distance);
        let margin = runner_up_distance - distance;
        if margin < self.minimum_margin {
            return None;
        }
        Some(Classification {
            label: label.to_owned(),
            distance,
            margin,
        })
    }
}

fn profile_distance(profile: &CalibrationProfile, features: HeadFeatures) -> f32 {
    let values = features.to_array();
    let means = profile.mean.to_array();
    let deviations = profile.standard_deviation.to_array();
    let squared_distance = values
        .into_iter()
        .zip(means)
        .zip(deviations)
        .zip(FEATURE_SCALE_FLOORS)
        .map(|(((value, mean), deviation), floor)| {
            let scale = deviation.max(floor);
            ((value - mean) / scale).powi(2)
        })
        .sum::<f32>();
    (squared_distance / HEAD_FEATURE_COUNT as f32).sqrt()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusChange {
    pub previous: Option<String>,
    pub current: String,
}

#[derive(Debug, Clone)]
struct Candidate {
    label: String,
    since: Duration,
    fast_since: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct AttentionTracker {
    current: Option<String>,
    candidate: Option<Candidate>,
    last_change: Option<Duration>,
    dwell: Duration,
    fast_dwell: Duration,
    cooldown: Duration,
}

impl AttentionTracker {
    pub fn new(dwell: Duration, cooldown: Duration) -> Self {
        Self::with_fast_dwell(dwell, dwell, cooldown)
    }

    pub fn with_fast_dwell(dwell: Duration, fast_dwell: Duration, cooldown: Duration) -> Self {
        Self {
            current: None,
            candidate: None,
            last_change: None,
            dwell,
            fast_dwell: fast_dwell.min(dwell),
            cooldown,
        }
    }

    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    pub fn observe(&mut self, observed: Option<&str>, now: Duration) -> Option<FocusChange> {
        self.observe_confident(observed, false, now)
    }

    pub fn observe_confident(
        &mut self,
        observed: Option<&str>,
        high_confidence: bool,
        now: Duration,
    ) -> Option<FocusChange> {
        let Some(observed) = observed else {
            self.candidate = None;
            return None;
        };
        if self.current.as_deref() == Some(observed) {
            self.candidate = None;
            return None;
        }

        if self
            .candidate
            .as_ref()
            .map(|candidate| candidate.label.as_str())
            != Some(observed)
        {
            self.candidate = Some(Candidate {
                label: observed.to_owned(),
                since: now,
                fast_since: high_confidence.then_some(now),
            });
        }

        let candidate = self.candidate.as_mut().expect("candidate was set above");
        if high_confidence {
            candidate.fast_since.get_or_insert(now);
        } else {
            candidate.fast_since = None;
        }
        let normally_dwelled = now.saturating_sub(candidate.since) >= self.dwell;
        let quickly_dwelled = candidate
            .fast_since
            .is_some_and(|since| now.saturating_sub(since) >= self.fast_dwell);
        let dwelled = normally_dwelled || quickly_dwelled;
        let cooled_down = self
            .last_change
            .is_none_or(|last_change| now.saturating_sub(last_change) >= self.cooldown);
        if !dwelled || !cooled_down {
            return None;
        }

        let previous = self.current.replace(observed.to_owned());
        self.candidate = None;
        self.last_change = Some(now);
        Some(FocusChange {
            previous,
            current: observed.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calibration::CalibrationProfile;

    fn features(value: f32) -> HeadFeatures {
        HeadFeatures::from_array([value; HEAD_FEATURE_COUNT])
    }

    fn calibration() -> CalibrationSet {
        let mut calibration = CalibrationSet::default();
        calibration.upsert(
            CalibrationProfile::from_samples(
                "left".to_owned(),
                &[features(-1.01), features(-1.0), features(-0.99)],
            )
            .unwrap(),
        );
        calibration.upsert(
            CalibrationProfile::from_samples(
                "right".to_owned(),
                &[features(0.99), features(1.0), features(1.01)],
            )
            .unwrap(),
        );
        calibration
    }

    #[test]
    fn presence_enters_idle_after_continuous_absence() {
        let mut presence = PresenceTracker::new(Duration::from_secs(10));
        assert_eq!(
            presence.observe(false, Duration::from_secs(9)),
            PresenceTransition::None
        );
        assert!(!presence.is_idle());
        assert_eq!(
            presence.observe(false, Duration::from_secs(10)),
            PresenceTransition::EnteredIdle
        );
        assert!(presence.is_idle());
    }

    #[test]
    fn presence_wakes_immediately_when_a_face_returns() {
        let mut presence = PresenceTracker::new(Duration::from_secs(10));
        presence.observe(true, Duration::from_secs(5));
        assert_eq!(
            presence.observe(false, Duration::from_secs(14)),
            PresenceTransition::None
        );
        assert_eq!(
            presence.observe(false, Duration::from_secs(15)),
            PresenceTransition::EnteredIdle
        );
        assert_eq!(
            presence.observe(true, Duration::from_secs(16)),
            PresenceTransition::BecameActive
        );
        assert!(!presence.is_idle());
    }

    #[test]
    fn classifies_nearest_profile() {
        let classifier = AttentionClassifier::new(&calibration(), 4.0, 0.5).unwrap();
        let classification = classifier.classify(features(-0.98)).unwrap();
        assert_eq!(classification.label, "left");
        assert!(classification.distance < 1.0);
        assert!(classification.margin > 1.0);
    }

    #[test]
    fn compares_margin_between_labels_not_same_label_prototypes() {
        let mut calibration = calibration();
        calibration.upsert(
            CalibrationProfile::from_prototype_samples(
                "left".to_owned(),
                "right-edge".to_owned(),
                &[features(0.5)],
            )
            .unwrap(),
        );
        let classifier = AttentionClassifier::new(&calibration, 4.0, 0.5).unwrap();
        let classification = classifier.classify(features(0.5)).unwrap();
        assert_eq!(classification.label, "left");
        assert_eq!(classification.distance, 0.0);
        assert!(classification.margin > 1.0);
    }

    #[test]
    fn rejects_distant_or_ambiguous_observation() {
        let classifier = AttentionClassifier::new(&calibration(), 4.0, 0.5).unwrap();
        assert_eq!(classifier.classify(features(10.0)), None);
        assert_eq!(classifier.classify(features(0.0)), None);
    }

    #[test]
    fn validates_classifier_configuration() {
        assert!(AttentionClassifier::new(&CalibrationSet::default(), 4.0, 0.5).is_err());
        assert!(AttentionClassifier::new(&calibration(), 0.0, 0.5).is_err());
        assert!(AttentionClassifier::new(&calibration(), f32::NAN, 0.5).is_err());
        assert!(AttentionClassifier::new(&calibration(), 4.0, -0.1).is_err());
    }

    #[test]
    fn requires_continuous_dwell_before_focus_change() {
        let mut tracker = AttentionTracker::new(Duration::from_millis(300), Duration::ZERO);
        assert_eq!(tracker.observe(Some("left"), Duration::ZERO), None);
        assert_eq!(
            tracker.observe(Some("left"), Duration::from_millis(299)),
            None
        );
        assert_eq!(
            tracker.observe(Some("left"), Duration::from_millis(300)),
            Some(FocusChange {
                previous: None,
                current: "left".to_owned(),
            })
        );
    }

    #[test]
    fn switches_faster_after_continuous_high_confidence() {
        let mut tracker = AttentionTracker::with_fast_dwell(
            Duration::from_millis(300),
            Duration::from_millis(100),
            Duration::ZERO,
        );
        assert_eq!(
            tracker.observe_confident(Some("left"), true, Duration::ZERO),
            None
        );
        assert_eq!(
            tracker.observe_confident(Some("left"), true, Duration::from_millis(99)),
            None
        );
        assert!(tracker
            .observe_confident(Some("left"), true, Duration::from_millis(100))
            .is_some());
    }

    #[test]
    fn zero_fast_dwell_switches_on_first_high_confidence_observation() {
        let mut tracker = AttentionTracker::with_fast_dwell(
            Duration::from_millis(100),
            Duration::ZERO,
            Duration::ZERO,
        );
        assert_eq!(
            tracker.observe_confident(Some("left"), true, Duration::ZERO),
            Some(FocusChange {
                previous: None,
                current: "left".to_owned(),
            })
        );
    }

    #[test]
    fn normal_confidence_resets_only_the_fast_dwell_path() {
        let mut tracker = AttentionTracker::with_fast_dwell(
            Duration::from_millis(300),
            Duration::from_millis(100),
            Duration::ZERO,
        );
        tracker.observe_confident(Some("left"), true, Duration::ZERO);
        tracker.observe_confident(Some("left"), false, Duration::from_millis(75));
        tracker.observe_confident(Some("left"), true, Duration::from_millis(100));
        assert_eq!(
            tracker.observe_confident(Some("left"), true, Duration::from_millis(175)),
            None
        );
        assert!(tracker
            .observe_confident(Some("left"), true, Duration::from_millis(200))
            .is_some());
    }

    #[test]
    fn missing_observation_resets_dwell() {
        let mut tracker = AttentionTracker::new(Duration::from_millis(100), Duration::ZERO);
        tracker.observe(Some("left"), Duration::ZERO);
        tracker.observe(None, Duration::from_millis(90));
        tracker.observe(Some("left"), Duration::from_millis(100));
        assert_eq!(
            tracker.observe(Some("left"), Duration::from_millis(190)),
            None
        );
        assert!(tracker
            .observe(Some("left"), Duration::from_millis(200))
            .is_some());
    }

    #[test]
    fn enforces_cooldown_between_changes() {
        let mut tracker =
            AttentionTracker::new(Duration::from_millis(100), Duration::from_millis(500));
        tracker.observe(Some("left"), Duration::ZERO);
        tracker.observe(Some("left"), Duration::from_millis(100));
        tracker.observe(Some("right"), Duration::from_millis(200));
        assert_eq!(
            tracker.observe(Some("right"), Duration::from_millis(500)),
            None
        );
        assert_eq!(
            tracker.observe(Some("right"), Duration::from_millis(600)),
            Some(FocusChange {
                previous: Some("left".to_owned()),
                current: "right".to_owned(),
            })
        );
    }
}

use std::collections::{BTreeMap, BTreeSet};

use color_eyre::eyre::{bail, Result};

use crate::hid::{KeyboardReport, KeyboardState};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Destination {
    pub label: String,
    pub address: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RouteReason {
    KeyEvent,
    HandoffRelease,
    DestinationInitialize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RouteAction {
    pub address: String,
    pub report: KeyboardReport,
    pub reason: RouteReason,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KeyRouting {
    None,
    Report(RouteAction),
    Force {
        label: String,
        actions: Vec<RouteAction>,
    },
}

#[derive(Debug)]
pub struct KeyboardRouter {
    destinations: BTreeMap<String, String>,
    selected: Option<String>,
    keyboard: KeyboardState,
    pressed_linux_keys: BTreeSet<u16>,
    suppressed_linux_keys: BTreeSet<u16>,
}

impl KeyboardRouter {
    pub fn new(destinations: impl IntoIterator<Item = Destination>) -> Result<Self> {
        let mut by_label = BTreeMap::new();
        let mut by_address = BTreeMap::new();
        for destination in destinations {
            if destination.label.is_empty() {
                bail!("routing destination label cannot be empty");
            }
            if destination.address.is_empty() {
                bail!(
                    "routing destination {:?} has an empty Bluetooth address",
                    destination.label
                );
            }
            if by_label
                .insert(destination.label.clone(), destination.address.clone())
                .is_some()
            {
                bail!(
                    "duplicate routing destination label {:?}",
                    destination.label
                );
            }
            if let Some(previous_label) =
                by_address.insert(destination.address.clone(), destination.label.clone())
            {
                bail!(
                    "routing destinations {:?} and {:?} use the same Bluetooth address {}",
                    previous_label,
                    destination.label,
                    destination.address
                );
            }
        }
        if by_label.is_empty() {
            bail!("at least one routing destination is required");
        }

        Ok(Self {
            destinations: by_label,
            selected: None,
            keyboard: KeyboardState::default(),
            pressed_linux_keys: BTreeSet::new(),
            suppressed_linux_keys: BTreeSet::new(),
        })
    }

    #[cfg(test)]
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub fn selected_address(&self) -> Option<&str> {
        self.destinations
            .get(self.selected.as_ref()?)
            .map(String::as_str)
    }

    pub fn select(&mut self, label: &str) -> Result<Vec<RouteAction>> {
        let Some(new_address) = self.destinations.get(label).cloned() else {
            bail!("no routing destination is configured for label {label:?}");
        };
        if self.selected.as_deref() == Some(label) {
            return Ok(Vec::new());
        }

        let mut actions = Vec::with_capacity(2);
        if let Some(old_address) = self
            .selected
            .as_ref()
            .and_then(|selected| self.destinations.get(selected))
        {
            actions.push(RouteAction {
                address: old_address.clone(),
                report: KeyboardReport::default(),
                reason: RouteReason::HandoffRelease,
            });
        }

        self.keyboard.release_all();
        self.selected = Some(label.to_owned());
        actions.push(RouteAction {
            address: new_address,
            report: KeyboardReport::default(),
            reason: RouteReason::DestinationInitialize,
        });
        Ok(actions)
    }

    pub fn release_selected(&mut self) -> Option<RouteAction> {
        self.keyboard.release_all();
        self.pressed_linux_keys.clear();
        self.suppressed_linux_keys.clear();
        let address = self.destinations.get(self.selected.as_ref()?)?.clone();
        Some(RouteAction {
            address,
            report: KeyboardReport::default(),
            reason: RouteReason::HandoffRelease,
        })
    }

    pub fn apply_linux_key_with_hotkeys(&mut self, code: u16, value: i32) -> Result<KeyRouting> {
        match value {
            0 => {
                self.pressed_linux_keys.remove(&code);
            }
            1 => {
                self.pressed_linux_keys.insert(code);
            }
            2 => {}
            _ => return Ok(KeyRouting::None),
        }

        if self.suppressed_linux_keys.contains(&code) {
            if value == 0 {
                self.suppressed_linux_keys.remove(&code);
            }
            return Ok(KeyRouting::None);
        }

        let command_held =
            self.pressed_linux_keys.contains(&125) || self.pressed_linux_keys.contains(&126);
        let forced_label = match (value, command_held, code) {
            (1, true, 26) => Some("left"),
            (1, true, 27) => Some("right"),
            _ => None,
        };
        if let Some(label) = forced_label {
            self.suppressed_linux_keys.insert(code);
            return Ok(KeyRouting::Force {
                label: label.to_owned(),
                actions: self.select(label)?,
            });
        }

        Ok(self
            .apply_linux_key(code, value)
            .map_or(KeyRouting::None, KeyRouting::Report))
    }

    pub fn apply_linux_key(&mut self, code: u16, value: i32) -> Option<RouteAction> {
        let report = self.keyboard.apply_linux_key(code, value)?;
        let label = self.selected.as_ref()?;
        let address = self
            .destinations
            .get(label)
            .expect("selected destination must remain configured")
            .clone();
        Some(RouteAction {
            address,
            report,
            reason: RouteReason::KeyEvent,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn router() -> KeyboardRouter {
        KeyboardRouter::new([
            Destination {
                label: "left".to_owned(),
                address: "E8:BF:B8:59:59:06".to_owned(),
            },
            Destination {
                label: "right".to_owned(),
                address: "68:5E:DD:55:7F:56".to_owned(),
            },
        ])
        .unwrap()
    }

    #[test]
    fn rejects_invalid_destination_sets() {
        assert!(KeyboardRouter::new([]).is_err());
        assert!(KeyboardRouter::new([
            Destination {
                label: "left".to_owned(),
                address: "one".to_owned(),
            },
            Destination {
                label: "left".to_owned(),
                address: "two".to_owned(),
            },
        ])
        .is_err());
        assert!(KeyboardRouter::new([
            Destination {
                label: "left".to_owned(),
                address: "same".to_owned(),
            },
            Destination {
                label: "right".to_owned(),
                address: "same".to_owned(),
            },
        ])
        .is_err());
    }

    #[test]
    fn initializes_first_selected_destination_released() {
        let mut router = router();
        assert_eq!(router.selected(), None);
        assert_eq!(
            router.select("left").unwrap(),
            [RouteAction {
                address: "E8:BF:B8:59:59:06".to_owned(),
                report: KeyboardReport::default(),
                reason: RouteReason::DestinationInitialize,
            }]
        );
        assert_eq!(router.selected(), Some("left"));
        assert!(router.select("left").unwrap().is_empty());
    }

    #[test]
    fn input_disconnect_releases_selected_destination_and_held_state() {
        let mut router = router();
        router.select("left").unwrap();
        router.apply_linux_key(125, 1);
        router.apply_linux_key(30, 1);

        assert_eq!(
            router.release_selected(),
            Some(RouteAction {
                address: "E8:BF:B8:59:59:06".to_owned(),
                report: KeyboardReport::default(),
                reason: RouteReason::HandoffRelease,
            })
        );
        assert_eq!(router.apply_linux_key(125, 0), None);
        assert_eq!(router.apply_linux_key(30, 0), None);
    }

    #[test]
    fn sends_key_state_only_to_selected_destination() {
        let mut router = router();
        assert!(router.apply_linux_key(30, 1).is_none());
        router.select("left").unwrap();
        assert_eq!(
            router.apply_linux_key(30, 1),
            Some(RouteAction {
                address: "E8:BF:B8:59:59:06".to_owned(),
                report: KeyboardReport {
                    modifiers: 0,
                    keys: [0x04, 0, 0, 0, 0, 0],
                },
                reason: RouteReason::KeyEvent,
            })
        );
    }

    #[test]
    fn command_brackets_force_destinations_and_consume_trigger_keys() {
        let mut router = router();
        router.select("right").unwrap();

        assert!(matches!(
            router.apply_linux_key_with_hotkeys(125, 1).unwrap(),
            KeyRouting::Report(_)
        ));
        assert_eq!(
            router.apply_linux_key_with_hotkeys(26, 1).unwrap(),
            KeyRouting::Force {
                label: "left".to_owned(),
                actions: vec![
                    RouteAction {
                        address: "68:5E:DD:55:7F:56".to_owned(),
                        report: KeyboardReport::default(),
                        reason: RouteReason::HandoffRelease,
                    },
                    RouteAction {
                        address: "E8:BF:B8:59:59:06".to_owned(),
                        report: KeyboardReport::default(),
                        reason: RouteReason::DestinationInitialize,
                    },
                ],
            }
        );
        assert_eq!(
            router.apply_linux_key_with_hotkeys(26, 2).unwrap(),
            KeyRouting::None
        );
        assert_eq!(
            router.apply_linux_key_with_hotkeys(26, 0).unwrap(),
            KeyRouting::None
        );
        assert_eq!(
            router.apply_linux_key_with_hotkeys(125, 0).unwrap(),
            KeyRouting::None
        );
    }

    #[test]
    fn command_right_bracket_forces_right_even_with_shift_held() {
        let mut router = router();
        router.select("left").unwrap();
        router.apply_linux_key_with_hotkeys(125, 1).unwrap();
        router.apply_linux_key_with_hotkeys(42, 1).unwrap();
        assert!(matches!(
            router.apply_linux_key_with_hotkeys(27, 1).unwrap(),
            KeyRouting::Force { ref label, .. } if label == "right"
        ));
        assert_eq!(router.selected(), Some("right"));
    }

    #[test]
    fn bracket_without_command_is_forwarded_normally() {
        let mut router = router();
        router.select("left").unwrap();
        assert!(matches!(
            router.apply_linux_key_with_hotkeys(26, 1).unwrap(),
            KeyRouting::Report(RouteAction {
                report: KeyboardReport {
                    keys: [0x2f, 0, 0, 0, 0, 0],
                    ..
                },
                ..
            })
        ));
    }

    #[test]
    fn releases_old_and_new_destinations_during_handoff() {
        let mut router = router();
        router.select("left").unwrap();
        router.apply_linux_key(42, 1);
        router.apply_linux_key(30, 1);

        assert_eq!(
            router.select("right").unwrap(),
            [
                RouteAction {
                    address: "E8:BF:B8:59:59:06".to_owned(),
                    report: KeyboardReport::default(),
                    reason: RouteReason::HandoffRelease,
                },
                RouteAction {
                    address: "68:5E:DD:55:7F:56".to_owned(),
                    report: KeyboardReport::default(),
                    reason: RouteReason::DestinationInitialize,
                },
            ]
        );
        assert_eq!(router.selected(), Some("right"));
        assert!(router.apply_linux_key(30, 0).is_none());
        assert!(router.apply_linux_key(42, 0).is_none());
    }

    #[test]
    fn rejects_an_unconfigured_label_without_switching() {
        let mut router = router();
        router.select("left").unwrap();
        assert!(router.select("center").is_err());
        assert_eq!(router.selected(), Some("left"));
    }
}

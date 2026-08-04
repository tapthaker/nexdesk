use std::collections::{BTreeMap, BTreeSet};

use color_eyre::eyre::{bail, Result};

use crate::hid::HidReport;

const LEFT_GUI_MASK: u8 = 1 << 3;
const RIGHT_GUI_MASK: u8 = 1 << 7;
const LEFT_BRACKET_USAGE: u8 = 0x2f;
const RIGHT_BRACKET_USAGE: u8 = 0x30;
const MOUSE_BUTTON_MASK: u8 = 0x1f;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Destination {
    pub label: String,
    pub address: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RouteReason {
    InputReport,
    HandoffRelease,
    DestinationInitialize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RouteAction {
    pub address: String,
    pub report: HidReport,
    pub reason: RouteReason,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReportRouting {
    None,
    Report(RouteAction),
    Force {
        label: String,
        actions: Vec<RouteAction>,
    },
}

#[derive(Debug)]
pub struct HidRouter {
    destinations: BTreeMap<String, String>,
    selected: Option<String>,
    physical_keyboard: [u8; 8],
    physical_consumer: [u8; 12],
    physical_mouse_buttons: u8,
    forwarded_keyboard: [u8; 8],
    forwarded_consumer: [u8; 12],
    forwarded_mouse_buttons: u8,
    suppressed_modifiers: u8,
    suppressed_keys: BTreeSet<u8>,
    suppressed_consumer_usages: BTreeSet<u16>,
    suppressed_mouse_buttons: u8,
}

impl HidRouter {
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
            physical_keyboard: [0; 8],
            physical_consumer: [0; 12],
            physical_mouse_buttons: 0,
            forwarded_keyboard: [0; 8],
            forwarded_consumer: [0; 12],
            forwarded_mouse_buttons: 0,
            suppressed_modifiers: 0,
            suppressed_keys: BTreeSet::new(),
            suppressed_consumer_usages: BTreeSet::new(),
            suppressed_mouse_buttons: 0,
        })
    }

    #[cfg(test)]
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub fn select(&mut self, label: &str) -> Result<Vec<RouteAction>> {
        let Some(new_address) = self.destinations.get(label).cloned() else {
            bail!("no routing destination is configured for label {label:?}");
        };
        if self.selected.as_deref() == Some(label) {
            return Ok(Vec::new());
        }

        let mut actions = Vec::with_capacity(6);
        if let Some(old_address) = self
            .selected
            .as_ref()
            .and_then(|selected| self.destinations.get(selected))
        {
            actions.extend(neutral_actions(old_address, RouteReason::HandoffRelease));
        }

        self.suppress_held_input();
        self.reset_forwarded_state();
        self.selected = Some(label.to_owned());
        actions.extend(neutral_actions(
            &new_address,
            RouteReason::DestinationInitialize,
        ));
        Ok(actions)
    }

    pub fn release_selected(&mut self) -> Vec<RouteAction> {
        let actions = self
            .selected
            .as_ref()
            .and_then(|label| self.destinations.get(label))
            .map(|address| neutral_actions(address, RouteReason::HandoffRelease))
            .unwrap_or_default();
        self.physical_keyboard = [0; 8];
        self.physical_consumer = [0; 12];
        self.physical_mouse_buttons = 0;
        self.suppressed_modifiers = 0;
        self.suppressed_keys.clear();
        self.suppressed_consumer_usages.clear();
        self.suppressed_mouse_buttons = 0;
        self.reset_forwarded_state();
        actions
    }

    pub fn apply_report_with_hotkeys(&mut self, report: HidReport) -> Result<ReportRouting> {
        match report {
            HidReport::Keyboard(payload) => self.apply_keyboard_report(payload),
            HidReport::Consumer(payload) => Ok(self.apply_consumer_report(payload)),
            HidReport::Mouse(payload) => Ok(self.apply_mouse_report(payload)),
        }
    }

    fn apply_keyboard_report(&mut self, payload: [u8; 8]) -> Result<ReportRouting> {
        let previous_keys = keyboard_usages(&self.physical_keyboard);
        let current_keys = keyboard_usages(&payload);
        let command_held = payload[0] & (LEFT_GUI_MASK | RIGHT_GUI_MASK) != 0;
        let forced = [(LEFT_BRACKET_USAGE, "left"), (RIGHT_BRACKET_USAGE, "right")]
            .into_iter()
            .find(|(usage, _)| {
                command_held && current_keys.contains(usage) && !previous_keys.contains(usage)
            });
        self.physical_keyboard = payload;

        if let Some((trigger, label)) = forced {
            let actions = self.select(label)?;
            if actions.is_empty() {
                self.suppressed_keys.insert(trigger);
            }
            return Ok(ReportRouting::Force {
                label: label.to_owned(),
                actions,
            });
        }

        self.suppressed_modifiers &= payload[0];
        self.suppressed_keys
            .retain(|usage| current_keys.contains(usage));

        let mut filtered = payload;
        filtered[0] &= !self.suppressed_modifiers;
        for usage in &mut filtered[2..] {
            if self.suppressed_keys.contains(usage) {
                *usage = 0;
            }
        }
        if filtered == self.forwarded_keyboard {
            return Ok(ReportRouting::None);
        }

        let Some(action) = self.route(HidReport::Keyboard(filtered)) else {
            return Ok(ReportRouting::None);
        };
        self.forwarded_keyboard = filtered;
        Ok(ReportRouting::Report(action))
    }

    fn apply_consumer_report(&mut self, payload: [u8; 12]) -> ReportRouting {
        self.physical_consumer = payload;
        let current_usages = consumer_usages(&payload);
        self.suppressed_consumer_usages
            .retain(|usage| current_usages.contains(usage));

        let mut filtered = payload;
        for usage in filtered.chunks_exact_mut(2) {
            let value = u16::from_le_bytes([usage[0], usage[1]]);
            if self.suppressed_consumer_usages.contains(&value) {
                usage.fill(0);
            }
        }
        if filtered == self.forwarded_consumer {
            return ReportRouting::None;
        }

        let Some(action) = self.route(HidReport::Consumer(filtered)) else {
            return ReportRouting::None;
        };
        self.forwarded_consumer = filtered;
        ReportRouting::Report(action)
    }

    fn apply_mouse_report(&mut self, payload: [u8; 9]) -> ReportRouting {
        let buttons = payload[0] & MOUSE_BUTTON_MASK;
        self.physical_mouse_buttons = buttons;
        self.suppressed_mouse_buttons &= buttons;

        let mut filtered = payload;
        filtered[0] &= !self.suppressed_mouse_buttons;
        let filtered_buttons = filtered[0] & MOUSE_BUTTON_MASK;
        let has_relative_input = filtered[1..].iter().any(|byte| *byte != 0);
        if !has_relative_input && filtered_buttons == self.forwarded_mouse_buttons {
            return ReportRouting::None;
        }

        let Some(action) = self.route(HidReport::Mouse(filtered)) else {
            return ReportRouting::None;
        };
        self.forwarded_mouse_buttons = filtered_buttons;
        ReportRouting::Report(action)
    }

    fn route(&self, report: HidReport) -> Option<RouteAction> {
        let label = self.selected.as_ref()?;
        let address = self
            .destinations
            .get(label)
            .expect("selected destination must remain configured")
            .clone();
        Some(RouteAction {
            address,
            report,
            reason: RouteReason::InputReport,
        })
    }

    fn suppress_held_input(&mut self) {
        self.suppressed_modifiers = self.physical_keyboard[0];
        self.suppressed_keys = keyboard_usages(&self.physical_keyboard);
        self.suppressed_consumer_usages = consumer_usages(&self.physical_consumer);
        self.suppressed_mouse_buttons = self.physical_mouse_buttons;
    }

    fn reset_forwarded_state(&mut self) {
        self.forwarded_keyboard = [0; 8];
        self.forwarded_consumer = [0; 12];
        self.forwarded_mouse_buttons = 0;
    }
}

fn neutral_actions(address: &str, reason: RouteReason) -> Vec<RouteAction> {
    HidReport::neutral_reports()
        .into_iter()
        .map(|report| RouteAction {
            address: address.to_owned(),
            report,
            reason,
        })
        .collect()
}

fn keyboard_usages(payload: &[u8; 8]) -> BTreeSet<u8> {
    payload[2..]
        .iter()
        .copied()
        .filter(|usage| *usage != 0)
        .collect()
}

fn consumer_usages(payload: &[u8; 12]) -> BTreeSet<u16> {
    payload
        .chunks_exact(2)
        .map(|usage| u16::from_le_bytes([usage[0], usage[1]]))
        .filter(|usage| *usage != 0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT_ADDRESS: &str = "E8:BF:B8:59:59:06";
    const RIGHT_ADDRESS: &str = "68:5E:DD:55:7F:56";

    fn router() -> HidRouter {
        HidRouter::new([
            Destination {
                label: "left".to_owned(),
                address: LEFT_ADDRESS.to_owned(),
            },
            Destination {
                label: "right".to_owned(),
                address: RIGHT_ADDRESS.to_owned(),
            },
        ])
        .unwrap()
    }

    fn keyboard(modifiers: u8, usages: &[u8]) -> HidReport {
        let mut payload = [0; 8];
        payload[0] = modifiers;
        payload[2..2 + usages.len()].copy_from_slice(usages);
        HidReport::Keyboard(payload)
    }

    fn consumer(usages: &[u16]) -> HidReport {
        let mut payload = [0; 12];
        for (slot, usage) in payload.chunks_exact_mut(2).zip(usages) {
            slot.copy_from_slice(&usage.to_le_bytes());
        }
        HidReport::Consumer(payload)
    }

    #[test]
    fn rejects_invalid_destination_sets() {
        assert!(HidRouter::new([]).is_err());
        assert!(HidRouter::new([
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
        assert!(HidRouter::new([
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
    fn initializes_every_report_on_the_first_destination() {
        let mut router = router();
        assert_eq!(router.selected(), None);
        assert_eq!(
            router.select("left").unwrap(),
            neutral_actions(LEFT_ADDRESS, RouteReason::DestinationInitialize)
        );
        assert_eq!(router.selected(), Some("left"));
        assert!(router.select("left").unwrap().is_empty());
    }

    #[test]
    fn proxies_keyboard_consumer_and_mouse_reports_to_only_the_selected_host() {
        let mut router = router();
        assert_eq!(
            router
                .apply_report_with_hotkeys(keyboard(0, &[0x04]))
                .unwrap(),
            ReportRouting::None
        );
        router
            .apply_report_with_hotkeys(HidReport::neutral_keyboard())
            .unwrap();
        router.select("left").unwrap();

        for report in [
            keyboard(0, &[0x04]),
            consumer(&[0x00e9]),
            HidReport::Mouse([0, 0, 0, 0xf8, 0xff, 0, 0, 0, 0]),
        ] {
            assert_eq!(
                router.apply_report_with_hotkeys(report).unwrap(),
                ReportRouting::Report(RouteAction {
                    address: LEFT_ADDRESS.to_owned(),
                    report,
                    reason: RouteReason::InputReport,
                })
            );
        }
    }

    #[test]
    fn command_brackets_switch_destinations_and_release_every_report() {
        let mut router = router();
        router.select("right").unwrap();
        assert!(matches!(
            router
                .apply_report_with_hotkeys(keyboard(LEFT_GUI_MASK, &[]))
                .unwrap(),
            ReportRouting::Report(_)
        ));

        let routing = router
            .apply_report_with_hotkeys(keyboard(LEFT_GUI_MASK, &[LEFT_BRACKET_USAGE]))
            .unwrap();
        let ReportRouting::Force { label, actions } = routing else {
            panic!("expected forced routing");
        };
        assert_eq!(label, "left");
        assert_eq!(
            actions,
            [
                neutral_actions(RIGHT_ADDRESS, RouteReason::HandoffRelease),
                neutral_actions(LEFT_ADDRESS, RouteReason::DestinationInitialize),
            ]
            .concat()
        );
        assert_eq!(router.selected(), Some("left"));

        assert_eq!(
            router
                .apply_report_with_hotkeys(keyboard(LEFT_GUI_MASK, &[]))
                .unwrap(),
            ReportRouting::None
        );
        assert_eq!(
            router.apply_report_with_hotkeys(keyboard(0, &[])).unwrap(),
            ReportRouting::None
        );
        assert!(matches!(
            router
                .apply_report_with_hotkeys(keyboard(0, &[0x04]))
                .unwrap(),
            ReportRouting::Report(RouteAction {
                report: HidReport::Keyboard([0, 0, 0x04, 0, 0, 0, 0, 0]),
                ..
            })
        ));
    }

    #[test]
    fn same_destination_shortcut_consumes_only_the_bracket() {
        let mut router = router();
        router.select("left").unwrap();
        router
            .apply_report_with_hotkeys(keyboard(LEFT_GUI_MASK, &[]))
            .unwrap();
        assert_eq!(
            router
                .apply_report_with_hotkeys(keyboard(LEFT_GUI_MASK, &[LEFT_BRACKET_USAGE]))
                .unwrap(),
            ReportRouting::Force {
                label: "left".to_owned(),
                actions: Vec::new(),
            }
        );
        assert_eq!(
            router
                .apply_report_with_hotkeys(keyboard(LEFT_GUI_MASK, &[]))
                .unwrap(),
            ReportRouting::None
        );
        assert!(matches!(
            router.apply_report_with_hotkeys(keyboard(0, &[])).unwrap(),
            ReportRouting::Report(RouteAction {
                report: HidReport::Keyboard([0, 0, 0, 0, 0, 0, 0, 0]),
                ..
            })
        ));
    }

    #[test]
    fn handoff_suppresses_held_consumer_usages_and_mouse_buttons() {
        let mut router = router();
        router.select("left").unwrap();
        router
            .apply_report_with_hotkeys(consumer(&[0x00e9]))
            .unwrap();
        router
            .apply_report_with_hotkeys(HidReport::Mouse([1, 0, 0, 0, 0, 0, 0, 0, 0]))
            .unwrap();
        router
            .apply_report_with_hotkeys(keyboard(LEFT_GUI_MASK, &[]))
            .unwrap();
        router
            .apply_report_with_hotkeys(keyboard(LEFT_GUI_MASK, &[RIGHT_BRACKET_USAGE]))
            .unwrap();

        assert_eq!(
            router
                .apply_report_with_hotkeys(consumer(&[0x00e9]))
                .unwrap(),
            ReportRouting::None
        );
        assert_eq!(
            router
                .apply_report_with_hotkeys(HidReport::Mouse([1, 0, 0, 0, 0, 0, 0, 0, 0]))
                .unwrap(),
            ReportRouting::None
        );
        router.apply_report_with_hotkeys(consumer(&[])).unwrap();
        router
            .apply_report_with_hotkeys(HidReport::neutral_mouse())
            .unwrap();
        assert!(matches!(
            router
                .apply_report_with_hotkeys(consumer(&[0x00e9]))
                .unwrap(),
            ReportRouting::Report(_)
        ));
        assert!(matches!(
            router
                .apply_report_with_hotkeys(HidReport::Mouse([1, 0, 0, 0, 0, 0, 0, 0, 0]))
                .unwrap(),
            ReportRouting::Report(_)
        ));
    }

    #[test]
    fn input_disconnect_releases_all_reports_and_held_state() {
        let mut router = router();
        router.select("left").unwrap();
        router
            .apply_report_with_hotkeys(keyboard(LEFT_GUI_MASK, &[0x04]))
            .unwrap();
        assert_eq!(
            router.release_selected(),
            neutral_actions(LEFT_ADDRESS, RouteReason::HandoffRelease)
        );
        assert_eq!(
            router.apply_report_with_hotkeys(keyboard(0, &[])).unwrap(),
            ReportRouting::None
        );
    }

    #[test]
    fn rejects_an_unconfigured_label_without_switching() {
        let mut router = router();
        router.select("left").unwrap();
        assert!(router.select("center").is_err());
        assert_eq!(router.selected(), Some("left"));
    }
}

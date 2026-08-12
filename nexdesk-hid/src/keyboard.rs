use std::collections::{BTreeMap, BTreeSet};

use crate::hid::HidReport;

const MOUSE_BUTTON_MASK: u8 = 0x1f;

/// Converts Linux evdev key transitions from one physical keyboard into the
/// reports already exposed by the Nexdesk Bluetooth HID identity.
#[derive(Debug, Default)]
pub struct EvdevKeyboardState {
    modifiers: u8,
    keys: BTreeSet<u8>,
    consumer_usages: BTreeSet<u16>,
}

impl EvdevKeyboardState {
    pub fn apply_linux_key(&mut self, code: u16, value: i32) -> Option<HidReport> {
        if value == 2 {
            // Bluetooth hosts synthesize repeats from the held-key report.
            return None;
        }
        let pressed = match value {
            0 => false,
            1 => true,
            _ => return None,
        };

        if let Some(mask) = linux_modifier_mask(code) {
            let previous = self.modifiers;
            if pressed {
                self.modifiers |= mask;
            } else {
                self.modifiers &= !mask;
            }
            return (previous != self.modifiers).then(|| self.keyboard_report());
        }

        if let Some(usage) = linux_key_to_hid_usage(code) {
            let changed = if pressed {
                self.keys.insert(usage)
            } else {
                self.keys.remove(&usage)
            };
            return changed.then(|| self.keyboard_report());
        }

        if let Some(usage) = linux_key_to_consumer_usage(code) {
            let changed = if pressed {
                self.consumer_usages.insert(usage)
            } else {
                self.consumer_usages.remove(&usage)
            };
            return changed.then(|| self.consumer_report());
        }

        None
    }

    fn keyboard_report(&self) -> HidReport {
        let mut payload = [0_u8; 8];
        payload[0] = self.modifiers;
        if self.keys.len() > 6 {
            payload[2..].fill(0x01); // Keyboard ErrorRollOver
        } else {
            for (slot, usage) in payload[2..].iter_mut().zip(&self.keys) {
                *slot = *usage;
            }
        }
        HidReport::Keyboard(payload)
    }

    fn consumer_report(&self) -> HidReport {
        let mut payload = [0_u8; 12];
        for (slot, usage) in payload.chunks_exact_mut(2).zip(&self.consumer_usages) {
            slot.copy_from_slice(&usage.to_le_bytes());
        }
        HidReport::Consumer(payload)
    }
}

fn linux_modifier_mask(code: u16) -> Option<u8> {
    Some(match code {
        29 => 1 << 0,  // KEY_LEFTCTRL
        42 => 1 << 1,  // KEY_LEFTSHIFT
        56 => 1 << 2,  // KEY_LEFTALT
        125 => 1 << 3, // KEY_LEFTMETA
        97 => 1 << 4,  // KEY_RIGHTCTRL
        54 => 1 << 5,  // KEY_RIGHTSHIFT
        100 => 1 << 6, // KEY_RIGHTALT
        126 => 1 << 7, // KEY_RIGHTMETA
        _ => return None,
    })
}

pub fn linux_key_to_hid_usage(code: u16) -> Option<u8> {
    Some(match code {
        1 => 0x29, // Esc
        2..=11 => [0x1e, 0x1f, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27][(code - 2) as usize],
        12 => 0x2d,                             // Minus
        13 => 0x2e,                             // Equal
        14 => 0x2a,                             // Backspace
        15 => 0x2b,                             // Tab
        16 => 0x14,                             // Q
        17 => 0x1a,                             // W
        18 => 0x08,                             // E
        19 => 0x15,                             // R
        20 => 0x17,                             // T
        21 => 0x1c,                             // Y
        22 => 0x18,                             // U
        23 => 0x0c,                             // I
        24 => 0x12,                             // O
        25 => 0x13,                             // P
        26 => 0x2f,                             // Left brace
        27 => 0x30,                             // Right brace
        28 => 0x28,                             // Enter
        30 => 0x04,                             // A
        31 => 0x16,                             // S
        32 => 0x07,                             // D
        33 => 0x09,                             // F
        34 => 0x0a,                             // G
        35 => 0x0b,                             // H
        36 => 0x0d,                             // J
        37 => 0x0e,                             // K
        38 => 0x0f,                             // L
        39 => 0x33,                             // Semicolon
        40 => 0x34,                             // Apostrophe
        41 => 0x35,                             // Grave
        43 => 0x31,                             // Backslash
        44 => 0x1d,                             // Z
        45 => 0x1b,                             // X
        46 => 0x06,                             // C
        47 => 0x19,                             // V
        48 => 0x05,                             // B
        49 => 0x11,                             // N
        50 => 0x10,                             // M
        51 => 0x36,                             // Comma
        52 => 0x37,                             // Dot
        53 => 0x38,                             // Slash
        55 => 0x55,                             // Keypad asterisk
        57 => 0x2c,                             // Space
        58 => 0x39,                             // Caps Lock
        59..=68 => (code - 59) as u8 + 0x3a,    // F1-F10
        69 => 0x53,                             // Num Lock
        70 => 0x47,                             // Scroll Lock
        71 => 0x5f,                             // Keypad 7
        72 => 0x60,                             // Keypad 8
        73 => 0x61,                             // Keypad 9
        74 => 0x56,                             // Keypad minus
        75 => 0x5c,                             // Keypad 4
        76 => 0x5d,                             // Keypad 5
        77 => 0x5e,                             // Keypad 6
        78 => 0x57,                             // Keypad plus
        79 => 0x59,                             // Keypad 1
        80 => 0x5a,                             // Keypad 2
        81 => 0x5b,                             // Keypad 3
        82 => 0x62,                             // Keypad 0
        83 => 0x63,                             // Keypad dot
        86 => 0x64,                             // Non-US backslash
        87 => 0x44,                             // F11
        88 => 0x45,                             // F12
        96 => 0x58,                             // Keypad Enter
        98 => 0x54,                             // Keypad slash
        99 => 0x46,                             // Print Screen
        102 => 0x4a,                            // Home
        103 => 0x52,                            // Up
        104 => 0x4b,                            // Page Up
        105 => 0x50,                            // Left
        106 => 0x4f,                            // Right
        107 => 0x4d,                            // End
        108 => 0x51,                            // Down
        109 => 0x4e,                            // Page Down
        110 => 0x49,                            // Insert
        111 => 0x4c,                            // Delete
        117 => 0x67,                            // Keypad equal
        119 => 0x48,                            // Pause
        121 => 0x85,                            // Keypad comma
        127 | 139 => 0x65,                      // Compose/Menu
        183..=194 => (code - 183) as u8 + 0x68, // F13-F24
        _ => return None,
    })
}

pub fn linux_key_to_consumer_usage(code: u16) -> Option<u16> {
    Some(match code {
        113 => 0x00e2,       // Mute
        114 => 0x00ea,       // Volume down
        115 => 0x00e9,       // Volume up
        128 | 166 => 0x00b7, // Stop
        158 => 0x0224,       // Browser back
        159 => 0x0225,       // Browser forward
        161 | 162 => 0x00b8, // Eject
        163 => 0x00b5,       // Next track
        164 => 0x00cd,       // Play/pause
        165 => 0x00b6,       // Previous track
        167 => 0x00b2,       // Record
        168 => 0x00b4,       // Rewind
        172 => 0x0223,       // Browser home
        173 => 0x0227,       // Browser refresh
        200 | 207 => 0x00b0, // Play
        201 => 0x00b1,       // Pause
        208 => 0x00b3,       // Fast forward
        217 => 0x0221,       // Search
        224 => 0x0070,       // Display brightness down
        225 => 0x006f,       // Display brightness up
        _ => return None,
    })
}

pub fn supports_linux_key(code: u16) -> bool {
    linux_modifier_mask(code).is_some()
        || linux_key_to_hid_usage(code).is_some()
        || linux_key_to_consumer_usage(code).is_some()
}

/// Merges complete HID state reports from independent keyboards. A key remains
/// held until every source that holds it releases or disconnects.
#[derive(Debug)]
pub struct InputReportMerger<S: Ord> {
    keyboards: BTreeMap<S, [u8; 8]>,
    consumers: BTreeMap<S, [u8; 12]>,
    mouse_buttons: BTreeMap<S, u8>,
}

impl<S: Ord> Default for InputReportMerger<S> {
    fn default() -> Self {
        Self {
            keyboards: BTreeMap::new(),
            consumers: BTreeMap::new(),
            mouse_buttons: BTreeMap::new(),
        }
    }
}

impl<S: Ord> InputReportMerger<S> {
    pub fn apply(&mut self, source: S, report: HidReport) -> Option<HidReport> {
        match report {
            HidReport::Keyboard(payload) => {
                let previous = merged_keyboard(&self.keyboards);
                if payload == [0; 8] {
                    self.keyboards.remove(&source);
                } else {
                    self.keyboards.insert(source, payload);
                }
                let current = merged_keyboard(&self.keyboards);
                (current != previous).then_some(HidReport::Keyboard(current))
            }
            HidReport::Consumer(payload) => {
                let previous = merged_consumer(&self.consumers);
                if payload == [0; 12] {
                    self.consumers.remove(&source);
                } else {
                    self.consumers.insert(source, payload);
                }
                let current = merged_consumer(&self.consumers);
                (current != previous).then_some(HidReport::Consumer(current))
            }
            HidReport::Mouse(mut payload) => {
                let previous_buttons = merged_mouse_buttons(&self.mouse_buttons);
                let buttons = payload[0] & MOUSE_BUTTON_MASK;
                if buttons == 0 {
                    self.mouse_buttons.remove(&source);
                } else {
                    self.mouse_buttons.insert(source, buttons);
                }
                let current_buttons = merged_mouse_buttons(&self.mouse_buttons);
                let has_relative_input = payload[1..].iter().any(|byte| *byte != 0);
                payload[0] = current_buttons;
                (has_relative_input || current_buttons != previous_buttons)
                    .then_some(HidReport::Mouse(payload))
            }
        }
    }

    pub fn remove(&mut self, source: &S) -> Vec<HidReport> {
        let mut reports = Vec::with_capacity(3);

        let previous_keyboard = merged_keyboard(&self.keyboards);
        if self.keyboards.remove(source).is_some() {
            let current = merged_keyboard(&self.keyboards);
            if current != previous_keyboard {
                reports.push(HidReport::Keyboard(current));
            }
        }

        let previous_consumer = merged_consumer(&self.consumers);
        if self.consumers.remove(source).is_some() {
            let current = merged_consumer(&self.consumers);
            if current != previous_consumer {
                reports.push(HidReport::Consumer(current));
            }
        }

        let previous_buttons = merged_mouse_buttons(&self.mouse_buttons);
        if self.mouse_buttons.remove(source).is_some() {
            let current_buttons = merged_mouse_buttons(&self.mouse_buttons);
            if current_buttons != previous_buttons {
                let mut payload = [0_u8; 9];
                payload[0] = current_buttons;
                reports.push(HidReport::Mouse(payload));
            }
        }

        reports
    }
}

fn merged_keyboard<S: Ord>(sources: &BTreeMap<S, [u8; 8]>) -> [u8; 8] {
    if sources.len() == 1 {
        return *sources
            .values()
            .next()
            .expect("single keyboard source must have one value");
    }

    let mut payload = [0_u8; 8];
    let mut usages = Vec::with_capacity(6);
    let mut error = None;
    for source in sources.values() {
        payload[0] |= source[0];
        for usage in &source[2..] {
            match *usage {
                0 => {}
                1..=3 => error = Some(error.map_or(*usage, |current: u8| current.min(*usage))),
                usage if !usages.contains(&usage) => usages.push(usage),
                _ => {}
            }
        }
    }

    if let Some(error) = error {
        payload[2..].fill(error);
    } else if usages.len() > 6 {
        payload[2..].fill(0x01);
    } else {
        for (slot, usage) in payload[2..].iter_mut().zip(usages) {
            *slot = usage;
        }
    }
    payload
}

fn merged_consumer<S: Ord>(sources: &BTreeMap<S, [u8; 12]>) -> [u8; 12] {
    if sources.len() == 1 {
        return *sources
            .values()
            .next()
            .expect("single consumer source must have one value");
    }

    let mut usages = Vec::with_capacity(6);
    for usage in sources
        .values()
        .flat_map(|payload| payload.chunks_exact(2))
        .map(|usage| u16::from_le_bytes([usage[0], usage[1]]))
        .filter(|usage| *usage != 0)
    {
        if !usages.contains(&usage) {
            usages.push(usage);
        }
    }
    let mut payload = [0_u8; 12];
    for (slot, usage) in payload.chunks_exact_mut(2).zip(usages) {
        slot.copy_from_slice(&usage.to_le_bytes());
    }
    payload
}

fn merged_mouse_buttons<S: Ord>(sources: &BTreeMap<S, u8>) -> u8 {
    sources.values().fold(0, |buttons, source| buttons | source) & MOUSE_BUTTON_MASK
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyboard(modifiers: u8, usages: &[u8]) -> HidReport {
        let mut payload = [0_u8; 8];
        payload[0] = modifiers;
        payload[2..2 + usages.len()].copy_from_slice(usages);
        HidReport::Keyboard(payload)
    }

    fn consumer(usages: &[u16]) -> HidReport {
        let mut payload = [0_u8; 12];
        for (slot, usage) in payload.chunks_exact_mut(2).zip(usages) {
            slot.copy_from_slice(&usage.to_le_bytes());
        }
        HidReport::Consumer(payload)
    }

    #[test]
    fn translates_evdev_keyboard_and_consumer_keys() {
        let mut state = EvdevKeyboardState::default();
        assert_eq!(state.apply_linux_key(42, 1), Some(keyboard(0x02, &[])));
        assert_eq!(state.apply_linux_key(30, 1), Some(keyboard(0x02, &[0x04])));
        assert_eq!(state.apply_linux_key(30, 2), None);
        assert_eq!(state.apply_linux_key(30, 1), None);
        assert_eq!(state.apply_linux_key(115, 1), Some(consumer(&[0x00e9])));
        assert_eq!(state.apply_linux_key(999, 1), None);
        assert_eq!(state.apply_linux_key(30, -1), None);
    }

    #[test]
    fn emits_keyboard_rollover_for_more_than_six_keys() {
        let mut state = EvdevKeyboardState::default();
        for code in [30, 48, 46, 32, 18, 33, 34] {
            state.apply_linux_key(code, 1);
        }
        assert_eq!(state.keyboard_report(), keyboard(0, &[1; 6]));
        state.apply_linux_key(34, 0);
        assert_ne!(state.keyboard_report(), keyboard(0, &[1; 6]));
    }

    #[test]
    fn maps_representative_linux_key_codes() {
        assert_eq!(linux_key_to_hid_usage(1), Some(0x29));
        assert_eq!(linux_key_to_hid_usage(30), Some(0x04));
        assert_eq!(linux_key_to_hid_usage(103), Some(0x52));
        assert_eq!(linux_key_to_hid_usage(194), Some(0x73));
        assert_eq!(linux_key_to_consumer_usage(113), Some(0x00e2));
        assert_eq!(linux_key_to_consumer_usage(164), Some(0x00cd));
        assert!(supports_linux_key(125));
        assert!(!supports_linux_key(272)); // BTN_LEFT is not a keyboard key.
    }

    #[test]
    fn preserves_a_single_sources_native_report_order() {
        let mut merger = InputReportMerger::default();
        let native_keyboard = HidReport::Keyboard([0x02, 0, 0x05, 0, 0x04, 0, 0, 0]);
        let native_consumer = consumer(&[0x00ea, 0x00e9]);

        assert_eq!(
            merger.apply("slicemk", native_keyboard),
            Some(native_keyboard)
        );
        assert_eq!(
            merger.apply("slicemk", native_consumer),
            Some(native_consumer)
        );
    }

    #[test]
    fn merges_duplicate_keys_until_every_source_releases_them() {
        let mut merger = InputReportMerger::default();
        assert_eq!(
            merger.apply("one", keyboard(0, &[0x04])),
            Some(keyboard(0, &[0x04]))
        );
        assert_eq!(merger.apply("two", keyboard(0, &[0x04])), None);
        assert_eq!(merger.apply("one", keyboard(0, &[])), None);
        assert_eq!(
            merger.apply("two", keyboard(0, &[])),
            Some(keyboard(0, &[]))
        );
    }

    #[test]
    fn merges_modifiers_keys_and_consumer_usages_across_sources() {
        let mut merger = InputReportMerger::default();
        merger.apply("one", keyboard(0x01, &[0x04]));
        assert_eq!(
            merger.apply("two", keyboard(0x20, &[0x05])),
            Some(keyboard(0x21, &[0x04, 0x05]))
        );
        merger.apply("one", consumer(&[0x00e9]));
        assert_eq!(
            merger.apply("two", consumer(&[0x00ea])),
            Some(consumer(&[0x00e9, 0x00ea]))
        );
    }

    #[test]
    fn disconnect_releases_only_the_removed_source() {
        let mut merger = InputReportMerger::default();
        merger.apply("one", keyboard(0, &[0x04]));
        merger.apply("two", keyboard(0, &[0x05]));
        merger.apply("one", consumer(&[0x00e9]));
        merger.apply("two", consumer(&[0x00ea]));
        merger.apply("one", HidReport::Mouse([1, 0, 0, 0, 0, 0, 0, 0, 0]));

        assert_eq!(
            merger.remove(&"one"),
            vec![
                keyboard(0, &[0x05]),
                consumer(&[0x00ea]),
                HidReport::neutral_mouse(),
            ]
        );
        assert!(merger.remove(&"missing").is_empty());
    }

    #[test]
    fn preserves_relative_mouse_input_while_merging_buttons() {
        let mut merger = InputReportMerger::default();
        merger.apply("one", HidReport::Mouse([1, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert_eq!(
            merger.apply("two", HidReport::Mouse([2, 4, 0, 0, 0, 0, 0, 0, 0])),
            Some(HidReport::Mouse([3, 4, 0, 0, 0, 0, 0, 0, 0]))
        );
    }
}

use std::collections::BTreeSet;

pub const KEYBOARD_REPORT_ID: u8 = 1;
pub const TRACKPAD_REPORT_ID: u8 = 0x31;

/// Original Bluetooth HID descriptor reported by Apple Magic Trackpad 2 A1535.
pub const TRACKPAD_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x85, 0x02, 0x05, 0x09, 0x19, 0x01, 0x29, 0x02, 0x15, 0x00,
    0x25, 0x01, 0x95, 0x02, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x06, 0x81, 0x03, 0x05, 0x01,
    0x09, 0x01, 0xa1, 0x00, 0x16, 0x81, 0xff, 0x26, 0x7f, 0x00, 0x36, 0xc3, 0xfe, 0x46, 0x3d, 0x01,
    0x65, 0x13, 0x55, 0x0d, 0x09, 0x30, 0x09, 0x31, 0x75, 0x08, 0x95, 0x02, 0x81, 0x06, 0x75, 0x08,
    0x95, 0x04, 0x81, 0x01, 0xc0, 0x06, 0x02, 0xff, 0x09, 0x55, 0x85, 0x55, 0x15, 0x00, 0x26, 0xff,
    0x00, 0x75, 0x08, 0x95, 0x40, 0xb1, 0xa2, 0xc0, 0x06, 0x00, 0xff, 0x09, 0x14, 0xa1, 0x01, 0x85,
    0x90, 0x05, 0x84, 0x75, 0x01, 0x95, 0x03, 0x15, 0x00, 0x25, 0x01, 0x09, 0x61, 0x05, 0x85, 0x09,
    0x44, 0x09, 0x46, 0x81, 0x02, 0x95, 0x05, 0x81, 0x01, 0x75, 0x08, 0x95, 0x01, 0x15, 0x00, 0x26,
    0xff, 0x00, 0x09, 0x65, 0x81, 0x02, 0xc0,
];

/// HIDP SET_REPORT(feature) request that enables native multitouch reports.
pub const TRACKPAD_ENABLE_MULTITOUCH: &[u8] = &[0x53, 0xf1, 0x02, 0x01];
/// Empty native multitouch frame used to release all contacts during handoff.
pub const TRACKPAD_RELEASE_PACKET: &[u8] = &[0xa1, TRACKPAD_REPORT_ID, 0x00, 0x00, 0x00];

pub const KEYBOARD_REPORT_DESCRIPTOR: &[u8] = &[
    0x05,
    0x01, // Usage Page (Generic Desktop)
    0x09,
    0x06, // Usage (Keyboard)
    0xa1,
    0x01, // Collection (Application)
    0x85,
    KEYBOARD_REPORT_ID, // Report ID
    0x05,
    0x07, // Usage Page (Keyboard)
    0x19,
    0xe0, // Usage Minimum (Keyboard Left Control)
    0x29,
    0xe7, // Usage Maximum (Keyboard Right GUI)
    0x15,
    0x00, // Logical Minimum (0)
    0x25,
    0x01, // Logical Maximum (1)
    0x75,
    0x01, // Report Size (1)
    0x95,
    0x08, // Report Count (8)
    0x81,
    0x02, // Input (Data, Variable, Absolute)
    0x95,
    0x01, // Report Count (1)
    0x75,
    0x08, // Report Size (8)
    0x81,
    0x01, // Input (Constant)
    0x95,
    0x05, // Report Count (5)
    0x75,
    0x01, // Report Size (1)
    0x05,
    0x08, // Usage Page (LEDs)
    0x19,
    0x01, // Usage Minimum (Num Lock)
    0x29,
    0x05, // Usage Maximum (Kana)
    0x91,
    0x02, // Output (Data, Variable, Absolute)
    0x95,
    0x01, // Report Count (1)
    0x75,
    0x03, // Report Size (3)
    0x91,
    0x01, // Output (Constant)
    0x95,
    0x06, // Report Count (6)
    0x75,
    0x08, // Report Size (8)
    0x15,
    0x00, // Logical Minimum (0)
    0x25,
    0x73, // Logical Maximum (115)
    0x05,
    0x07, // Usage Page (Keyboard)
    0x19,
    0x00, // Usage Minimum (No event)
    0x29,
    0x73, // Usage Maximum (Keyboard F24)
    0x81,
    0x00, // Input (Data, Array, Absolute)
    0xc0, // End Collection
];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KeyboardReport {
    pub modifiers: u8,
    pub keys: [u8; 6],
}

impl KeyboardReport {
    pub fn as_bytes(self) -> [u8; 8] {
        let mut bytes = [0_u8; 8];
        bytes[0] = self.modifiers;
        bytes[2..].copy_from_slice(&self.keys);
        bytes
    }

    pub fn interrupt_packet(self) -> [u8; 10] {
        let mut packet = [0_u8; 10];
        packet[0] = 0xa1; // HID DATA, input report
        packet[1] = KEYBOARD_REPORT_ID;
        packet[2..].copy_from_slice(&self.as_bytes());
        packet
    }
}

#[derive(Debug, Default)]
pub struct KeyboardState {
    modifiers: u8,
    keys: BTreeSet<u8>,
}

impl KeyboardState {
    pub fn apply_linux_key(&mut self, code: u16, value: i32) -> Option<KeyboardReport> {
        if value == 2 {
            return None;
        }
        let pressed = match value {
            0 => false,
            1 => true,
            _ => return None,
        };

        let changed = if let Some(mask) = linux_modifier_mask(code) {
            let previous = self.modifiers;
            if pressed {
                self.modifiers |= mask;
            } else {
                self.modifiers &= !mask;
            }
            previous != self.modifiers
        } else if let Some(usage) = linux_key_to_hid_usage(code) {
            if pressed {
                self.keys.insert(usage)
            } else {
                self.keys.remove(&usage)
            }
        } else {
            return None;
        };

        changed.then(|| self.report())
    }

    pub fn release_all(&mut self) -> KeyboardReport {
        self.modifiers = 0;
        self.keys.clear();
        self.report()
    }

    pub fn report(&self) -> KeyboardReport {
        let mut keys = [0_u8; 6];
        if self.keys.len() > keys.len() {
            keys.fill(0x01); // Keyboard ErrorRollOver
        } else {
            for (slot, usage) in keys.iter_mut().zip(&self.keys) {
                *slot = *usage;
            }
        }
        KeyboardReport {
            modifiers: self.modifiers,
            keys,
        }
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
        119 => 0x48,                            // Pause
        127 | 139 => 0x65,                      // Compose/Menu
        183..=194 => (code - 183) as u8 + 0x68, // F13-F24
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_keyboard_interrupt_packet() {
        let report = KeyboardReport {
            modifiers: 0x02,
            keys: [0x04, 0x05, 0, 0, 0, 0],
        };
        assert_eq!(
            report.interrupt_packet(),
            [0xa1, 0x01, 0x02, 0, 0x04, 0x05, 0, 0, 0, 0]
        );
    }

    #[test]
    fn tracks_modifiers_and_keys() {
        let mut state = KeyboardState::default();
        assert_eq!(state.apply_linux_key(42, 1).unwrap().modifiers, 0x02);
        assert_eq!(
            state.apply_linux_key(30, 1).unwrap().keys,
            [0x04, 0, 0, 0, 0, 0]
        );
        assert!(state.apply_linux_key(30, 2).is_none());
        assert_eq!(state.apply_linux_key(30, 0).unwrap().keys, [0; 6]);
        assert_eq!(state.apply_linux_key(42, 0).unwrap().modifiers, 0);
    }

    #[test]
    fn ignores_unknown_and_duplicate_events() {
        let mut state = KeyboardState::default();
        assert!(state.apply_linux_key(999, 1).is_none());
        assert!(state.apply_linux_key(30, -1).is_none());
        assert!(state.apply_linux_key(30, 1).is_some());
        assert!(state.apply_linux_key(30, 1).is_none());
        assert!(state.apply_linux_key(31, 0).is_none());
    }

    #[test]
    fn emits_rollover_until_six_or_fewer_keys_remain() {
        let mut state = KeyboardState::default();
        for code in 30..=36 {
            state.apply_linux_key(code, 1);
        }
        assert_eq!(state.report().keys, [1; 6]);
        state.apply_linux_key(36, 0);
        assert_ne!(state.report().keys, [1; 6]);
    }

    #[test]
    fn releases_all_keys_and_modifiers() {
        let mut state = KeyboardState::default();
        state.apply_linux_key(29, 1);
        state.apply_linux_key(30, 1);
        assert_eq!(state.release_all(), KeyboardReport::default());
        assert_eq!(state.report(), KeyboardReport::default());
    }

    #[test]
    fn maps_representative_linux_key_codes() {
        assert_eq!(linux_key_to_hid_usage(1), Some(0x29));
        assert_eq!(linux_key_to_hid_usage(2), Some(0x1e));
        assert_eq!(linux_key_to_hid_usage(11), Some(0x27));
        assert_eq!(linux_key_to_hid_usage(30), Some(0x04));
        assert_eq!(linux_key_to_hid_usage(57), Some(0x2c));
        assert_eq!(linux_key_to_hid_usage(103), Some(0x52));
        assert_eq!(linux_key_to_hid_usage(194), Some(0x73));
        assert_eq!(linux_key_to_hid_usage(29), None);
    }

    #[test]
    fn trackpad_protocol_uses_native_multitouch_report() {
        assert_eq!(TRACKPAD_REPORT_ID, 0x31);
        assert_eq!(TRACKPAD_ENABLE_MULTITOUCH, &[0x53, 0xf1, 0x02, 0x01]);
        assert_eq!(TRACKPAD_RELEASE_PACKET, &[0xa1, 0x31, 0, 0, 0]);
        assert_eq!(
            &TRACKPAD_REPORT_DESCRIPTOR[..8],
            &[0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x85, 0x02]
        );
    }

    #[test]
    fn report_descriptor_declares_keyboard_report_id() {
        assert_eq!(
            &KEYBOARD_REPORT_DESCRIPTOR[..8],
            &[5, 1, 9, 6, 0xa1, 1, 0x85, 1]
        );
        assert_eq!(KEYBOARD_REPORT_DESCRIPTOR.last(), Some(&0xc0));
    }
}

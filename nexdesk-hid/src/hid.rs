use color_eyre::eyre::{bail, Result};

pub const KEYBOARD_REPORT_ID: u8 = 1;
pub const CONSUMER_REPORT_ID: u8 = 2;
pub const MOUSE_REPORT_ID: u8 = 3;
pub const TRACKPAD_REPORT_ID: u8 = 0x31;

const KEYBOARD_PAYLOAD_LEN: usize = 8;
const CONSUMER_PAYLOAD_LEN: usize = 12;
const MOUSE_PAYLOAD_LEN: usize = 9;
const MAX_INTERRUPT_PACKET_LEN: usize = 2 + CONSUMER_PAYLOAD_LEN;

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

/// The SliceMK's native report descriptor, mirrored by the Bluetooth identity.
///
/// Report 1 is a six-key keyboard, report 2 carries six Consumer Control usages,
/// and report 3 carries five mouse buttons, X/Y, vertical wheel, and AC Pan.
pub const SLICEMK_REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0x00,
    0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x05, 0x07, 0x75, 0x08, 0x95, 0x01, 0x81, 0x03,
    0x05, 0x07, 0x15, 0x00, 0x26, 0xff, 0x00, 0x19, 0x00, 0x29, 0xff, 0x75, 0x08, 0x95, 0x06, 0x81,
    0x00, 0xc0, 0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0x85, 0x02, 0x05, 0x0c, 0x15, 0x00, 0x26, 0xff,
    0x0f, 0x19, 0x00, 0x2a, 0xff, 0x0f, 0x75, 0x10, 0x95, 0x06, 0x81, 0x00, 0xc0, 0x05, 0x01, 0x09,
    0x02, 0xa1, 0x01, 0x85, 0x03, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x05, 0x15,
    0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x05, 0x81, 0x02, 0x75, 0x03, 0x95, 0x01, 0x81, 0x03, 0x05,
    0x01, 0x09, 0x30, 0x09, 0x31, 0x16, 0xff, 0x81, 0x26, 0xff, 0x7f, 0x75, 0x10, 0x95, 0x02, 0x81,
    0x06, 0xa1, 0x02, 0x09, 0x38, 0x16, 0xff, 0x81, 0x26, 0xff, 0x7f, 0x35, 0x00, 0x45, 0x00, 0x75,
    0x10, 0x95, 0x01, 0x81, 0x06, 0xc0, 0xa1, 0x02, 0x05, 0x0c, 0x0a, 0x38, 0x02, 0x16, 0xff, 0x81,
    0x26, 0xff, 0x7f, 0x35, 0x00, 0x45, 0x00, 0x75, 0x10, 0x95, 0x01, 0x81, 0x06, 0xc0, 0xc0, 0xc0,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HidReport {
    Keyboard([u8; KEYBOARD_PAYLOAD_LEN]),
    Consumer([u8; CONSUMER_PAYLOAD_LEN]),
    Mouse([u8; MOUSE_PAYLOAD_LEN]),
}

impl HidReport {
    pub const fn neutral_keyboard() -> Self {
        Self::Keyboard([0; KEYBOARD_PAYLOAD_LEN])
    }

    pub const fn neutral_consumer() -> Self {
        Self::Consumer([0; CONSUMER_PAYLOAD_LEN])
    }

    pub const fn neutral_mouse() -> Self {
        Self::Mouse([0; MOUSE_PAYLOAD_LEN])
    }

    pub const fn neutral_reports() -> [Self; 3] {
        [
            Self::neutral_keyboard(),
            Self::neutral_consumer(),
            Self::neutral_mouse(),
        ]
    }

    pub fn from_source_packet(packet: &[u8]) -> Result<Self> {
        let Some(report_id) = packet.first().copied() else {
            bail!("empty SliceMK HID report");
        };
        let payload = &packet[1..];
        match report_id {
            KEYBOARD_REPORT_ID => Ok(Self::Keyboard(payload.try_into().map_err(|_| {
                color_eyre::eyre::eyre!(
                    "keyboard report has {} payload bytes; expected {KEYBOARD_PAYLOAD_LEN}",
                    payload.len()
                )
            })?)),
            CONSUMER_REPORT_ID => Ok(Self::Consumer(payload.try_into().map_err(|_| {
                color_eyre::eyre::eyre!(
                    "consumer report has {} payload bytes; expected {CONSUMER_PAYLOAD_LEN}",
                    payload.len()
                )
            })?)),
            MOUSE_REPORT_ID => Ok(Self::Mouse(payload.try_into().map_err(|_| {
                color_eyre::eyre::eyre!(
                    "mouse report has {} payload bytes; expected {MOUSE_PAYLOAD_LEN}",
                    payload.len()
                )
            })?)),
            _ => bail!("unsupported SliceMK HID report ID {report_id}"),
        }
    }

    pub const fn report_id(self) -> u8 {
        match self {
            Self::Keyboard(_) => KEYBOARD_REPORT_ID,
            Self::Consumer(_) => CONSUMER_REPORT_ID,
            Self::Mouse(_) => MOUSE_REPORT_ID,
        }
    }

    pub fn interrupt_packet(self) -> InterruptPacket {
        let mut packet = InterruptPacket {
            bytes: [0; MAX_INTERRUPT_PACKET_LEN],
            len: 0,
        };
        packet.bytes[0] = 0xa1; // HID DATA, input report
        packet.bytes[1] = self.report_id();
        let payload = match &self {
            Self::Keyboard(payload) => &payload[..],
            Self::Consumer(payload) => &payload[..],
            Self::Mouse(payload) => &payload[..],
        };
        packet.bytes[2..2 + payload.len()].copy_from_slice(payload);
        packet.len = 2 + payload.len();
        packet
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InterruptPacket {
    bytes: [u8; MAX_INTERRUPT_PACKET_LEN],
    len: usize,
}

impl InterruptPacket {
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub const fn len(&self) -> usize {
        self.len
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_slicemk_report_without_translation() {
        let keyboard = [1, 0x08, 0, 0x04, 0x05, 0, 0, 0, 0];
        assert_eq!(
            HidReport::from_source_packet(&keyboard).unwrap(),
            HidReport::Keyboard([0x08, 0, 0x04, 0x05, 0, 0, 0, 0])
        );

        let consumer = [2, 0xe9, 0, 0xea, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            HidReport::from_source_packet(&consumer).unwrap(),
            HidReport::Consumer([0xe9, 0, 0xea, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        );

        let mouse = [3, 1, 4, 0, 0xfc, 0xff, 1, 0, 0, 0];
        assert_eq!(
            HidReport::from_source_packet(&mouse).unwrap(),
            HidReport::Mouse([1, 4, 0, 0xfc, 0xff, 1, 0, 0, 0])
        );
    }

    #[test]
    fn rejects_unknown_or_malformed_source_reports() {
        assert!(HidReport::from_source_packet(&[]).is_err());
        assert!(HidReport::from_source_packet(&[4, 0]).is_err());
        assert!(HidReport::from_source_packet(&[1, 0]).is_err());
        assert!(HidReport::from_source_packet(&[2_u8; 12]).is_err());
    }

    #[test]
    fn prefixes_native_reports_for_bluetooth_hidp() {
        let keyboard = HidReport::Keyboard([0x02, 0, 0x04, 0x05, 0, 0, 0, 0]);
        assert_eq!(
            keyboard.interrupt_packet().as_slice(),
            [0xa1, 1, 0x02, 0, 0x04, 0x05, 0, 0, 0, 0]
        );

        let consumer = HidReport::Consumer([0xe9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            consumer.interrupt_packet().as_slice(),
            [0xa1, 2, 0xe9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn neutral_reports_release_keyboard_consumer_and_mouse_state() {
        let reports = HidReport::neutral_reports();
        assert_eq!(reports[0], HidReport::Keyboard([0; 8]));
        assert_eq!(reports[1], HidReport::Consumer([0; 12]));
        assert_eq!(reports[2], HidReport::Mouse([0; 9]));
    }

    #[test]
    fn slicemk_descriptor_declares_keyboard_consumer_and_mouse_reports() {
        assert_eq!(SLICEMK_REPORT_DESCRIPTOR.len(), 176);
        assert!(SLICEMK_REPORT_DESCRIPTOR
            .windows(8)
            .any(|window| window == [0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x85, 0x01]));
        assert!(SLICEMK_REPORT_DESCRIPTOR
            .windows(8)
            .any(|window| window == [0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0x85, 0x02]));
        assert!(SLICEMK_REPORT_DESCRIPTOR
            .windows(8)
            .any(|window| window == [0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x85, 0x03]));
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
}

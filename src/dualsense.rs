//! Reads a DualSense over USB HID. The input report layout (report 0x01) is
//! the one the Linux hid-playstation driver documents.

use crate::feedback::*;
use hidapi::{HidApi, HidDevice};
use std::error::Error;

const SONY: u16 = 0x054c;
const DUALSENSE: u16 = 0x0ce6;
const DUALSENSE_EDGE: u16 = 0x0df2;

// ponytail: USB only. Over Bluetooth the DualSense sends report 0x31 with the
// same fields shifted by one byte, after a feature-report request.
pub fn open() -> Result<HidDevice, Box<dyn Error>> {
    let api = HidApi::new()?;
    for pid in [DUALSENSE, DUALSENSE_EDGE] {
        if let Ok(device) = api.open(SONY, pid) {
            return Ok(device);
        }
    }
    Err("No DualSense found. Connect it to this PC with a USB data cable.".into())
}

/// The D-pad hat: 0 = up, then clockwise in eighths; 8 = released.
const HAT: [u32; 8] = [
    DPAD_UP,
    DPAD_UP | DPAD_RIGHT,
    DPAD_RIGHT,
    DPAD_DOWN | DPAD_RIGHT,
    DPAD_DOWN,
    DPAD_DOWN | DPAD_LEFT,
    DPAD_LEFT,
    DPAD_UP | DPAD_LEFT,
];

/// Raw stick byte (0..255, centre 128, up/left = 0) to the SDL range.
fn axis(raw: u8) -> i16 {
    ((raw as i16) - 128) * 256
}

pub fn parse(report: &[u8]) -> Option<ControllerState> {
    if report.len() < 12 || report[0] != 0x01 {
        return None;
    }
    let (b0, b1, b2) = (report[8], report[9], report[10]);
    let bit = |byte: u8, n: u8, button: u32| if byte >> n & 1 == 1 { button } else { 0 };
    let buttons = HAT.get((b0 & 0xf) as usize).copied().unwrap_or(0)
        | bit(b0, 4, BOX)
        | bit(b0, 5, CROSS)
        | bit(b0, 6, MOON)
        | bit(b0, 7, PYRAMID)
        | bit(b1, 0, L1)
        | bit(b1, 1, R1)
        | bit(b1, 4, SHARE)
        | bit(b1, 5, OPTIONS)
        | bit(b1, 6, L3)
        | bit(b1, 7, R3)
        | bit(b2, 0, PS)
        | bit(b2, 1, TOUCHPAD);
    Some(ControllerState {
        buttons,
        l2: report[5],
        r2: report[6],
        left: (axis(report[1]), axis(report[2])),
        right: (axis(report[3]), axis(report[4])),
    })
}

/// What the PS5 asks the controller to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    /// Adaptive trigger effects: (effect type, 10 parameters) for each trigger.
    Triggers { left: (u8, [u8; 10]), right: (u8, [u8; 10]) },
    /// Motor strengths, 0-255.
    Rumble { left: u8, right: u8 },
}

/// Turns every effect off; sent when the session ends so a trigger isn't left stiff.
pub const RESET: [Output; 2] = [
    Output::Triggers { left: (0x05, [0; 10]), right: (0x05, [0; 10]) },
    Output::Rumble { left: 0, right: 0 },
];

/// The USB output report (0x02) for a command. Byte offsets are SDL's
/// DS5EffectsState plus one for the report ID; the flag bits are what chiaki-ng
/// sets (Controller::SetTriggerEffects / SetDualSenseRumble).
pub fn output_report(out: &Output) -> [u8; 48] {
    let mut r = [0u8; 48];
    r[0] = 0x02;
    r[2] = 0x40;
    match out {
        Output::Triggers { left, right } => {
            r[1] = 0x04 | 0x08; // left and right trigger effects
            r[11] = right.0;
            r[12..22].copy_from_slice(&right.1);
            r[22] = left.0;
            r[23..33].copy_from_slice(&left.1);
        }
        Output::Rumble { left, right } => {
            r[1] = 0x02;
            r[39] = 0x04; // rumble as current firmware expects it
            r[3] = *right;
            r[4] = *left;
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_output_reports() {
        let triggers = Output::Triggers { left: (0x21, [1; 10]), right: (0x26, [2; 10]) };
        let r = output_report(&triggers);
        assert_eq!((r[0], r[1], r[2]), (0x02, 0x0c, 0x40));
        assert_eq!((r[11], &r[12..22], r[22], &r[23..33]), (0x26, &[2u8; 10][..], 0x21, &[1u8; 10][..]));

        let r = output_report(&Output::Rumble { left: 200, right: 100 });
        assert_eq!((r[1], r[2], r[3], r[4], r[39]), (0x02, 0x40, 100, 200, 0x04));
    }

    #[test]
    fn parses_a_usb_report() {
        let mut r = [0u8; 64];
        r[0] = 0x01;
        r[1..5].copy_from_slice(&[128, 0, 255, 128]); // left stick up, right stick right
        r[5] = 10; // L2 partly pulled
        r[8] = 0x20 | 0x02; // Cross, D-pad right
        r[9] = 0x01 | 0x20; // L1, Options
        r[10] = 0x01; // PS
        let s = parse(&r).unwrap();
        assert_eq!(s.buttons, CROSS | DPAD_RIGHT | L1 | OPTIONS | PS);
        assert_eq!((s.l2, s.r2), (10, 0));
        assert_eq!(s.left, (0, -32768));
        assert_eq!(s.right, (32512, 0));

        r[8] = 0x08; // hat released
        assert_eq!(parse(&r).unwrap().buttons & (DPAD_UP | DPAD_DOWN | DPAD_LEFT | DPAD_RIGHT), 0);
        assert!(parse(&[0x31; 78]).is_none()); // Bluetooth report
    }
}

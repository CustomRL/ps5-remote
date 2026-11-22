//! The DualSense over HID, by USB or Bluetooth. Report layouts are the ones the
//! Linux hid-playstation driver documents: over USB input is report 0x01;
//! over Bluetooth it's 0x31 with the same fields one byte later, and output
//! reports carry a sequence number and a CRC-32.

use crate::feedback::*;
use hidapi::{HidApi, HidDevice};
use std::error::Error;

const SONY: u16 = 0x054c;
const DUALSENSE: u16 = 0x0ce6;
const DUALSENSE_EDGE: u16 = 0x0df2;
/// Reading this feature report (calibration) switches a Bluetooth DualSense
/// from its reduced input report to the full one. Harmless over USB.
const FEATURE_CALIBRATION: u8 = 0x05;

pub fn open() -> Result<HidDevice, Box<dyn Error>> {
    let api = HidApi::new()?;
    for pid in [DUALSENSE, DUALSENSE_EDGE] {
        if let Ok(device) = api.open(SONY, pid) {
            let mut feature = [0u8; 41];
            feature[0] = FEATURE_CALIBRATION;
            let _ = device.get_feature_report(&mut feature);
            return Ok(device);
        }
    }
    Err("No DualSense found. Connect it to this PC by USB cable or pair it over Bluetooth.".into())
}

/// True for a Bluetooth input report (once the controller sends full reports).
pub fn is_bluetooth_report(report: &[u8]) -> bool {
    report.first() == Some(&0x31)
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

/// A full input report (USB 0x01 or Bluetooth 0x31) to a controller state.
/// Bluetooth's reduced 10-byte 0x01 report (before the feature read) is ignored.
pub fn parse(report: &[u8]) -> Option<ControllerState> {
    // `r` starts at the left stick's X byte.
    let r = match report.first()? {
        0x01 if report.len() >= 12 => &report[1..],
        0x31 if report.len() >= 13 => &report[2..],
        _ => return None,
    };
    let (b0, b1, b2) = (r[7], r[8], r[9]);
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
        l2: r[4],
        r2: r[5],
        left: (axis(r[0]), axis(r[1])),
        right: (axis(r[2]), axis(r[3])),
    })
}

/// What the PS5 asks the controller to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    /// Adaptive trigger effects: (effect type, 10 parameters) for each trigger.
    Triggers { left: (u8, [u8; 10]), right: (u8, [u8; 10]) },
    /// Motor strengths, 0-255.
    Rumble { left: u8, right: u8 },
    /// Light bar colour (red, green, blue) and the player number on the
    /// player LEDs (None: off).
    Lights { rgb: [u8; 3], player: Option<u8> },
}

/// Turns every effect off; sent when the session ends so a trigger isn't left stiff.
pub const RESET: [Output; 3] = [
    Output::Triggers { left: (0x05, [0; 10]), right: (0x05, [0; 10]) },
    Output::Rumble { left: 0, right: 0 },
    Output::Lights { rgb: [0; 3], player: None },
];

/// The player LEDs' pattern for a player index, as SDL lights them: the centre
/// LED for the first player, then two, three, four and all five LEDs. 0x20
/// switches them at once instead of fading.
fn player_leds(player: Option<u8>) -> u8 {
    const LEDS: [u8; 5] = [0x04, 0x0a, 0x15, 0x1b, 0x1f];
    player.map_or(0, |p| LEDS[p as usize % LEDS.len()] | 0x20)
}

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
        Output::Lights { rgb, player } => {
            // Light bar and player LEDs. Over Bluetooth the light bar may first
            // need hid-playstation's "lightbar setup" release; USB doesn't.
            r[2] |= 0x04 | 0x10;
            r[44] = player_leds(*player);
            r[45..48].copy_from_slice(rgb);
        }
    }
    r
}

/// The Bluetooth form of a USB output report: report 0x31, a sequence number
/// (0-15) in the high nibble, tag 0x10, the same 47 bytes, padding, and a
/// CRC-32 of 0xA2 followed by everything before it (hid-playstation's layout).
pub fn bluetooth_report(usb: &[u8; 48], seq: u8) -> [u8; 78] {
    let mut r = [0u8; 78];
    r[0] = 0x31;
    r[1] = (seq & 0xf) << 4;
    r[2] = 0x10;
    r[3..50].copy_from_slice(&usb[1..]);
    let crc = crc32(&[&[0xa2], &r[..74]].concat());
    r[74..].copy_from_slice(&crc.to_le_bytes());
    r
}

/// Standard CRC-32 (IEEE, reflected), as the DualSense checks.
fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 == 1 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 };
        }
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_bluetooth_report_like_usb() {
        let mut usb = [0u8; 64];
        usb[0] = 0x01;
        usb[1..12].copy_from_slice(&[10, 20, 30, 40, 50, 60, 0, 0x28, 0x01, 0x01, 0]);
        let mut bt = [0u8; 78];
        bt[0] = 0x31;
        bt[2..13].copy_from_slice(&usb[1..12]);
        assert_eq!(parse(&bt), parse(&usb));
        assert!(parse(&usb).is_some() && is_bluetooth_report(&bt) && !is_bluetooth_report(&usb));
        assert!(parse(&[0x01; 10]).is_none(), "Bluetooth's reduced report");
    }

    #[test]
    fn wraps_output_for_bluetooth() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926); // the standard CRC-32 check value
        let usb = output_report(&Output::Rumble { left: 200, right: 100 });
        let bt = bluetooth_report(&usb, 3);
        assert_eq!((bt[0], bt[1], bt[2]), (0x31, 0x30, 0x10));
        assert_eq!(&bt[3..50], &usb[1..]);
        let crc = crc32(&[&[0xa2], &bt[..74]].concat());
        assert_eq!(bt[74..], crc.to_le_bytes());
    }

    #[test]
    fn builds_output_reports() {
        let triggers = Output::Triggers { left: (0x21, [1; 10]), right: (0x26, [2; 10]) };
        let r = output_report(&triggers);
        assert_eq!((r[0], r[1], r[2]), (0x02, 0x0c, 0x40));
        assert_eq!((r[11], &r[12..22], r[22], &r[23..33]), (0x26, &[2u8; 10][..], 0x21, &[1u8; 10][..]));

        let r = output_report(&Output::Rumble { left: 200, right: 100 });
        assert_eq!((r[1], r[2], r[3], r[4], r[39]), (0x02, 0x40, 100, 200, 0x04));

        // Offsets from hid-playstation's dualsense_output_report_common, plus the report ID.
        let r = output_report(&Output::Lights { rgb: [255, 128, 0], player: Some(1) });
        assert_eq!((r[1], r[2], r[44], &r[45..48]), (0x00, 0x40 | 0x04 | 0x10, 0x0a | 0x20, &[255u8, 128, 0][..]));
        let r = output_report(&Output::Lights { rgb: [0; 3], player: None });
        assert_eq!((r[44], &r[45..48]), (0x00, &[0u8; 3][..]));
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
    }
}

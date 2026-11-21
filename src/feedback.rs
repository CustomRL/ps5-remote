//! Turns controller states into the PS5's two input packet payloads, ported
//! from chiaki-ng lib/src/feedback.c and feedbacksender.c:
//! - "feedback state": stick positions (and motion), sent on change and every 200 ms;
//! - "feedback history": button/trigger events, newest first, each packet
//!   repeating up to 8 older events and resent 20/50/100/200 ms later, so one
//!   lost packet doesn't leave a button stuck.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

// Button bits, as chiaki's ChiakiControllerButton.
pub const CROSS: u32 = 1 << 0;
pub const MOON: u32 = 1 << 1;
pub const BOX: u32 = 1 << 2;
pub const PYRAMID: u32 = 1 << 3;
pub const DPAD_LEFT: u32 = 1 << 4;
pub const DPAD_RIGHT: u32 = 1 << 5;
pub const DPAD_UP: u32 = 1 << 6;
pub const DPAD_DOWN: u32 = 1 << 7;
pub const L1: u32 = 1 << 8;
pub const R1: u32 = 1 << 9;
pub const L3: u32 = 1 << 10;
pub const R3: u32 = 1 << 11;
pub const OPTIONS: u32 = 1 << 12;
pub const SHARE: u32 = 1 << 13;
pub const TOUCHPAD: u32 = 1 << 14;
pub const PS: u32 = 1 << 15;
pub const NAMES: [&str; 16] = [
    "Cross", "Circle", "Square", "Triangle", "Left", "Right", "Up", "Down", "L1", "R1", "L3", "R3", "Options",
    "Create", "Touchpad", "PS",
];

/// Sticks use the SDL convention: -32768..32767, up and left negative.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct ControllerState {
    pub buttons: u32,
    pub l2: u8,
    pub r2: u8,
    pub left: (i16, i16),
    pub right: (i16, i16),
}

pub enum Out {
    /// (sequence number, payload) for a FEEDBACK_STATE packet.
    State(u16, Vec<u8>),
    /// (sequence number, event count, payload) for a FEEDBACK_HISTORY packet.
    History(u16, u8, Vec<u8>),
}

const STATE_INTERVAL: Duration = Duration::from_millis(200);
const HISTORY_TAIL: [u64; 4] = [20, 50, 100, 200];
const HISTORY_KEEP: usize = 8;

/// chiaki_feedback_state_format_v12(). Motion is fixed at chiaki's idle values
/// (no rotation, gravity on y); its bytes come from compiling chiaki's formatter.
// ponytail: no gyro/accel yet; send the DualSense's motion data when a game needs it.
pub fn state_payload(s: &ControllerState) -> Vec<u8> {
    let mut p = vec![
        0xa0, 0xff, 0x7f, 0xff, 0x7f, 0xff, 0x7f, 0xff, 0x7f, 0x99, 0x99, 0xff, 0x7f, 0xfe, 0xf7, 0xef, 0x1f,
    ];
    for v in [s.left.0, s.left.1, s.right.0, s.right.1] {
        p.extend(v.to_be_bytes());
    }
    p.extend([0, 0, 1]);
    p
}

/// chiaki_feedback_history_event_set_button(). `bit` is a button bit, or 16/17
/// for the analog L2/R2. Buttons up to R1 and the triggers carry their value in
/// a third byte; L3 and later encode press/release in the code itself.
fn button_event(bit: u32, value: u8) -> Vec<u8> {
    const CODES: [u8; 10] = [0x88, 0x89, 0x8a, 0x8b, 0x82, 0x83, 0x80, 0x81, 0x84, 0x85];
    const TWO_BYTE: [u8; 6] = [0x8f, 0x90, 0x8c, 0x8d, 0x91, 0x8e]; // L3, R3, Options, Create, Touchpad, PS
    match bit {
        0..=9 => vec![0x80, CODES[bit as usize], value],
        16 | 17 => vec![0x80, 0x86 + (bit - 16) as u8, value],
        _ => vec![0x80, TWO_BYTE[bit as usize - 10] + if value != 0 { 0x20 } else { 0 }],
    }
}

pub struct Feedback {
    prev: ControllerState,
    state_seq: u16,
    last_state: Instant,
    events: VecDeque<Vec<u8>>,
    history_seq: u16,
    last_history: Option<(u16, u8, Vec<u8>)>,
    last_history_at: Instant,
    tail_resends: usize,
}

impl Feedback {
    pub fn new() -> Self {
        Feedback {
            prev: ControllerState::default(),
            state_seq: 0,
            last_state: Instant::now(),
            events: VecDeque::new(),
            history_seq: 0,
            last_history: None,
            last_history_at: Instant::now(),
            tail_resends: HISTORY_TAIL.len(),
        }
    }

    /// Packets to send for a new controller state.
    pub fn update(&mut self, now: ControllerState) -> Vec<Out> {
        let prev = std::mem::replace(&mut self.prev, now);
        let mut out = Vec::new();
        // chiaki's order: releases, then presses, then the analog triggers.
        for pressed in [false, true] {
            for bit in 0..16 {
                let (was, is) = (prev.buttons >> bit & 1 == 1, now.buttons >> bit & 1 == 1);
                if was != is && is == pressed {
                    out.push(self.push_event(button_event(bit, if is { 0xff } else { 0 })));
                }
            }
        }
        for (bit, was, is) in [(16, prev.l2, now.l2), (17, prev.r2, now.r2)] {
            if was != is {
                out.push(self.push_event(button_event(bit, is)));
            }
        }
        if (prev.left, prev.right) != (now.left, now.right) {
            out.push(self.next_state());
        }
        out
    }

    /// Packets that are due by time: the periodic state and history resends.
    pub fn tick(&mut self) -> Vec<Out> {
        let mut out = Vec::new();
        if self.last_state.elapsed() >= STATE_INTERVAL {
            out.push(self.next_state());
        }
        if let Some((seq, count, payload)) = &self.last_history {
            if self.tail_resends < HISTORY_TAIL.len()
                && self.last_history_at.elapsed() >= Duration::from_millis(HISTORY_TAIL[self.tail_resends])
            {
                self.tail_resends += 1;
                out.push(Out::History(*seq, *count, payload.clone()));
            }
        }
        out
    }

    fn next_state(&mut self) -> Out {
        self.last_state = Instant::now();
        self.state_seq = self.state_seq.wrapping_add(1);
        Out::State(self.state_seq.wrapping_sub(1), state_payload(&self.prev))
    }

    fn push_event(&mut self, event: Vec<u8>) -> Out {
        self.events.push_front(event);
        self.history_seq = self.history_seq.wrapping_add(1);
        // The packet is numbered by its newest event.
        let payload = self.events.iter().flatten().copied().collect();
        let packet = (self.history_seq.wrapping_sub(1), self.events.len() as u8, payload);
        self.events.truncate(HISTORY_KEEP);
        self.last_history = Some(packet.clone());
        self.last_history_at = Instant::now();
        self.tail_resends = 0;
        Out::History(packet.0, packet.1, packet.2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected bytes come from compiling chiaki-ng's feedback.c formatters with gcc.
    #[test]
    fn state_payload_matches_chiaki() {
        let s = ControllerState { left: (1234, -2000), right: (32767, -32768), ..Default::default() };
        let expected = [
            0xa0, 0xff, 0x7f, 0xff, 0x7f, 0xff, 0x7f, 0xff, 0x7f, 0x99, 0x99, 0xff, 0x7f, 0xfe, 0xf7, 0xef, 0x1f, 0x04,
            0xd2, 0xf8, 0x30, 0x7f, 0xff, 0x80, 0x00, 0x00, 0x00, 0x01,
        ];
        assert_eq!(state_payload(&s), expected);
    }

    #[test]
    fn button_events_match_chiaki() {
        let three = [0x88, 0x89, 0x8a, 0x8b, 0x82, 0x83, 0x80, 0x81, 0x84, 0x85];
        for (bit, code) in three.iter().enumerate() {
            assert_eq!(button_event(bit as u32, 0xff), [0x80, *code, 0xff]);
            assert_eq!(button_event(bit as u32, 0), [0x80, *code, 0x00]);
        }
        let two = [(10, 0xaf, 0x8f), (11, 0xb0, 0x90), (12, 0xac, 0x8c), (13, 0xad, 0x8d), (14, 0xb1, 0x91), (15, 0xae, 0x8e)];
        for (bit, down, up) in two {
            assert_eq!(button_event(bit, 0xff), [0x80, down]);
            assert_eq!(button_event(bit, 0), [0x80, up]);
        }
        assert_eq!(button_event(16, 0x40), [0x80, 0x86, 0x40]);
        assert_eq!(button_event(17, 0xff), [0x80, 0x87, 0xff]);
    }

    #[test]
    fn history_is_newest_first_and_numbered_by_newest_event() {
        let mut f = Feedback::new();
        let press = f.update(ControllerState { buttons: CROSS | OPTIONS, ..Default::default() });
        let Out::History(seq, count, payload) = &press[1] else { panic!("expected history") };
        assert_eq!((*seq, *count), (1, 2));
        assert_eq!(payload, &[0x80, 0xac, 0x80, 0x88, 0xff]); // Options pressed, then the older Cross
        let release = f.update(ControllerState::default());
        // Releases go first: Cross (bit 0) then Options (bit 12), each a new packet.
        let Out::History(seq, count, _) = &release[1] else { panic!("expected history") };
        assert_eq!((*seq, *count), (3, 4));
        assert_eq!(release.len(), 2, "no state packet when the sticks didn't move");
    }
}

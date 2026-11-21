//! DualSense haptics. A PS5 talking to a DualSense doesn't send classic rumble:
//! it sends haptics as audio (16-bit stereo at 3 kHz, 10 ms per frame), which
//! drives the controller's two voice-coil actuators. Over USB those are channels
//! 3 and 4 of the controller's own sound device ("Speakers (DualSense Wireless
//! Controller)", 4 channels at 48 kHz), as chiaki-ng plays them. Without that
//! device (e.g. over Bluetooth), the haptics' strength drives the rumble motors.

use crate::dualsense::Output;
use crate::video::{AvHeader, seq_lt};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, StreamConfig};
use std::collections::VecDeque;
use std::error::Error;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

const RATE: f64 = 3000.0;
/// Haptics older than this are dropped, so they never trail the game (chiaki: 60 ms).
const MAX_QUEUED: usize = 180;
/// Opus, in the AV header's codec byte (haptics packets carry it too).
const CODEC: u8 = 5;

/// Stereo haptic samples waiting for the controller.
pub type Queue = Arc<Mutex<VecDeque<(i16, i16)>>>;

pub enum Haptics {
    /// Played on the DualSense's actuators.
    Actuators { queue: Queue, next: Option<u16> },
    /// Turned into motor strengths.
    Rumble { out: Sender<Output>, next: Option<u16>, last: (u8, u8) },
}

/// Opens the DualSense's sound device for haptics. Keep the stream alive.
pub fn open_actuators() -> Result<(cpal::Stream, Queue), Box<dyn Error>> {
    let is_dualsense = |d: &cpal::Device| {
        d.description().is_ok_and(|n| {
            let n = n.to_string();
            n.contains("DualSense") || n.contains("Wireless Controller")
        })
    };
    let device = cpal::default_host()
        .output_devices()?
        .find(is_dualsense)
        .ok_or("the DualSense has no sound device here (it needs USB)")?;
    let config = device.default_output_config()?;
    let channels = config.channels() as usize;
    if channels < 4 {
        return Err(format!("the DualSense sound device has {channels} channels, not 4").into());
    }
    let queue = Queue::default();
    let q = queue.clone();
    // Linear interpolation from 3 kHz up to the device rate (48 kHz).
    let step = RATE / config.sample_rate() as f64;
    let (mut prev, mut next, mut pos) = ((0i16, 0i16), (0i16, 0i16), 0.0f64);
    let stream = device.build_output_stream(
        StreamConfig { channels: channels as u16, sample_rate: config.sample_rate(), buffer_size: BufferSize::Default },
        move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
            let mut q = q.lock().unwrap();
            for frame in out.chunks_mut(channels) {
                pos += step;
                while pos >= 1.0 {
                    prev = next;
                    next = q.pop_front().unwrap_or((0, 0));
                    pos -= 1.0;
                }
                let lerp = |a: i16, b: i16| (a as f64 + (b as f64 - a as f64) * pos) as f32 / 32768.0;
                frame.fill(0.0);
                frame[2] = lerp(prev.0, next.0);
                frame[3] = lerp(prev.1, next.1);
            }
        },
        |e| eprintln!("haptics output: {e}"),
        None,
    )?;
    stream.play()?;
    Ok((stream, queue))
}

/// Motor strength for a frame of haptics: like chiaki, the average loudness,
/// with quiet frames (below 100 of 65536) counting as none.
fn strength(samples: &[(i16, i16)]) -> (u8, u8) {
    let n = samples.len().max(1) as u32;
    let avg = |f: fn(&(i16, i16)) -> i16| samples.iter().map(|s| f(s).unsigned_abs() as u32 * 2).sum::<u32>() / n;
    let motor = |a: u32| if a < 100 { 0 } else { (a >> 8).min(255) as u8 };
    (motor(avg(|s| s.0)), motor(avg(|s| s.1)))
}

impl Haptics {
    pub fn actuators(queue: Queue) -> Self {
        Haptics::Actuators { queue, next: None }
    }

    pub fn rumble(out: Sender<Output>) -> Self {
        Haptics::Rumble { out, next: None, last: (0, 0) }
    }

    /// One decrypted haptics packet: its units are raw 16-bit little-endian
    /// stereo frames, played once each in order (late or repeated ones are dropped).
    pub fn push(&mut self, h: &AvHeader, data: &[u8]) {
        let unit_size = (h.units_fec >> 8) as usize;
        let source = (h.units_fec & 0xf) as usize;
        if h.codec != CODEC || unit_size == 0 || data.len() < unit_size * source {
            return;
        }
        for i in 0..source {
            let index = h.frame_index.wrapping_add(i as u16);
            let next = match self {
                Haptics::Actuators { next, .. } | Haptics::Rumble { next, .. } => next,
            };
            if next.is_some_and(|n| seq_lt(index, n)) {
                continue;
            }
            *next = Some(index.wrapping_add(1));
            let samples: Vec<(i16, i16)> = data[i * unit_size..(i + 1) * unit_size]
                .chunks_exact(4)
                .map(|c| (i16::from_le_bytes([c[0], c[1]]), i16::from_le_bytes([c[2], c[3]])))
                .collect();
            match self {
                Haptics::Actuators { queue, .. } => {
                    let mut q = queue.lock().unwrap();
                    q.extend(samples);
                    let excess = q.len().saturating_sub(MAX_QUEUED);
                    q.drain(..excess);
                }
                Haptics::Rumble { out, last, .. } => {
                    let now = strength(&samples);
                    if now != *last {
                        *last = now;
                        let _ = out.send(Output::Rumble { left: now.0, right: now.1 });
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(frame_index: u16, unit_size: u16, units: u16) -> AvHeader {
        AvHeader {
            is_video: false,
            is_haptics: true,
            codec: CODEC,
            frame_index,
            unit_index: 0,
            units_total: units,
            units_fec: unit_size << 8 | units,
            key_pos: 0,
            adaptive_stream_index: 0,
            data_offset: 0,
        }
    }

    #[test]
    fn plays_each_frame_once_in_order() {
        let queue = Queue::default();
        let mut h = Haptics::actuators(queue.clone());
        // Two frames of two stereo samples each: (1, -1), (2, -2) | (3, -3), (4, -4).
        let data: Vec<u8> = [1i16, -1, 2, -2, 3, -3, 4, -4].iter().flat_map(|s| s.to_le_bytes()).collect();
        h.push(&header(7, 8, 2), &data);
        h.push(&header(7, 8, 2), &data); // repeated: ignored
        h.push(&header(6, 8, 2), &data); // older (frames 6 and 7): ignored
        assert_eq!(queue.lock().unwrap().iter().copied().collect::<Vec<_>>(), [(1, -1), (2, -2), (3, -3), (4, -4)]);
    }

    #[test]
    fn turns_loudness_into_motor_strength() {
        assert_eq!(strength(&[(0, 0); 30]), (0, 0));
        assert_eq!(strength(&[(30, 0); 30]), (0, 0), "below chiaki's threshold");
        assert_eq!(strength(&[(16384, -32768); 30]), (128, 255));
    }
}

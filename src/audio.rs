//! Audio: Opus frames from the PS5's audio packets to the PC's speakers.
//! Packet layout from chiaki-ng audioreceiver.c. Each packet carries a few
//! fixed-size Opus frames plus copies of the frames just before them, so one
//! lost packet costs nothing. Playback goes through cpal.

use crate::video::{AvHeader, seq_lt};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, StreamConfig};
use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};

/// Opus, in the AV header's codec byte.
const CODEC_OPUS: u8 = 5;
/// Frames buffered before playback starts (chiaki's jitter prefill).
const PREFILL_FRAMES: usize = 3;
/// Most consecutive lost frames that get filled with Opus loss concealment.
const MAX_CONCEALED: u16 = 5;

/// The 14-byte audio header from STREAMINFO.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Header {
    pub channels: u8,
    pub rate: u32,
    /// Samples per channel in one Opus frame.
    pub frame_size: u32,
}

pub fn parse_header(b: &[u8]) -> Option<Header> {
    if b.len() < 14 || b[0] == 0 || b[0] > 2 {
        return None;
    }
    let be = |i: usize| u32::from_be_bytes(b[i..i + 4].try_into().unwrap());
    Some(Header { channels: b[0], rate: be(2), frame_size: be(6) })
}

/// Interleaved samples waiting for the sound card.
pub type Buffer = Arc<Mutex<VecDeque<f32>>>;

/// Starts playback on the default output device. Keep the returned stream alive.
pub fn start_output(h: Header) -> Result<(cpal::Stream, Buffer), Box<dyn Error>> {
    let device = cpal::default_host().default_output_device().ok_or("no audio output device")?;
    let out_channels = device.default_output_config()?.channels() as usize;
    let config = StreamConfig { channels: out_channels as u16, sample_rate: h.rate, buffer_size: BufferSize::Default };
    let buffer = Buffer::default();
    let queue = buffer.clone();
    let in_channels = h.channels as usize;
    let prefill = h.frame_size as usize * in_channels * PREFILL_FRAMES;
    let mut playing = false;
    let stream = device.build_output_stream(
        config,
        move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
            let mut q = queue.lock().unwrap();
            playing = playing && !q.is_empty() || q.len() >= prefill;
            for frame in out.chunks_mut(out_channels) {
                // The PS5's channels go to the first device channels; extra ones stay silent.
                let mut sample = [0.0f32; 2];
                for s in sample.iter_mut().take(in_channels) {
                    *s = if playing { q.pop_front().unwrap_or(0.0) } else { 0.0 };
                }
                for (i, o) in frame.iter_mut().enumerate() {
                    *o = if i < in_channels { sample[i] } else { 0.0 };
                }
            }
        },
        |e| eprintln!("audio output: {e}"),
        None,
    )?;
    stream.play()?;
    Ok((stream, buffer))
}

pub struct Audio {
    decoder: opus::Decoder,
    header: Header,
    next: Option<u16>,
    buffer: Buffer,
    pcm: Vec<f32>,
    pub frames: u64,
    pub concealed: u64,
}

impl Audio {
    pub fn new(header: Header, buffer: Buffer) -> Result<Self, Box<dyn Error>> {
        let channels = if header.channels == 1 { opus::Channels::Mono } else { opus::Channels::Stereo };
        Ok(Audio {
            decoder: opus::Decoder::new(header.rate, channels)?,
            header,
            next: None,
            buffer,
            pcm: vec![0.0; header.frame_size as usize * header.channels as usize],
            frames: 0,
            concealed: 0,
        })
    }

    /// One decrypted audio packet.
    pub fn push(&mut self, h: &AvHeader, data: &[u8]) {
        let unit_size = (h.units_fec >> 8) as usize;
        let (source, copies) = (h.units_fec & 0xf, (h.units_fec >> 4) & 0xf);
        if h.codec != CODEC_OPUS
            || h.is_haptics
            || unit_size == 0
            || source + copies != h.units_total
            || data.len() != unit_size * h.units_total as usize
        {
            return;
        }
        let unit = |i: u16| &data[i as usize * unit_size..(i as usize + 1) * unit_size];
        // The copies are of the frames just before this packet's: oldest first, so
        // they can fill a gap. On the very first packet they may be filler, so skip them.
        if self.next.is_some() {
            for i in 0..copies {
                self.frame(h.frame_index.wrapping_sub(copies - i), unit(source + i));
            }
        }
        for i in 0..source {
            self.frame(h.frame_index.wrapping_add(i), unit(i));
        }
    }

    fn frame(&mut self, index: u16, opus: &[u8]) {
        if let Some(next) = self.next {
            if seq_lt(index, next) {
                return; // already played
            }
            let missing = index.wrapping_sub(next);
            if missing <= MAX_CONCEALED {
                for _ in 0..missing {
                    self.decode(&[]); // empty input = Opus packet-loss concealment
                    self.concealed += 1;
                }
            }
        }
        self.decode(opus);
        self.frames += 1;
        self.next = Some(index.wrapping_add(1));
    }

    fn decode(&mut self, opus: &[u8]) {
        let Ok(n) = self.decoder.decode_float(opus, &mut self.pcm, false) else { return };
        let mut q = self.buffer.lock().unwrap();
        q.extend(&self.pcm[..n * self.header.channels as usize]);
        // The PS5's clock and the sound card's drift apart; cap the delay at
        // 200 ms by dropping the oldest audio.
        let max = self.header.rate as usize / 5 * self.header.channels as usize;
        if q.len() > max {
            let excess = q.len() - max;
            q.drain(..excess);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_stream_audio_header() {
        let b = [2, 16, 0, 0, 0xbb, 0x80, 0, 0, 0x01, 0xe0, 0, 0, 0, 1];
        assert_eq!(parse_header(&b), Some(Header { channels: 2, rate: 48000, frame_size: 480 }));
        assert_eq!(parse_header(&b[..10]), None);
    }

    #[test]
    fn plays_each_frame_once_and_conceals_gaps() {
        let header = Header { channels: 2, rate: 48000, frame_size: 480 };
        let buffer = Buffer::default();
        let mut a = Audio::new(header, buffer.clone()).unwrap();
        // One 10 ms Opus frame of silence, used for every unit.
        let mut enc = opus::Encoder::new(48000, opus::Channels::Stereo, opus::Application::Audio).unwrap();
        let mut packet = vec![0u8; 200];
        let n = enc.encode_float(&[0.0; 960], &mut packet).unwrap();
        packet.truncate(n);
        let size = packet.len() as u16;
        // A packet with 2 frames (10, 11) and 1 copy (of frame 9).
        let h = |frame_index| AvHeader {
            is_video: false,
            is_haptics: false,
            codec: CODEC_OPUS,
            frame_index,
            unit_index: 0,
            units_total: 3,
            units_fec: size << 8 | 1 << 4 | 2,
            key_pos: 0,
            adaptive_stream_index: 0,
            data_offset: 0,
        };
        let data = packet.repeat(3);
        a.push(&h(10), &data);
        assert_eq!((a.frames, a.concealed), (2, 0), "first packet: copies skipped");
        a.push(&h(10), &data);
        assert_eq!(a.frames, 2, "duplicates are not replayed");
        a.push(&h(15), &data); // copy is frame 14; 12 and 13 are lost
        assert_eq!((a.frames, a.concealed), (5, 2));
        assert_eq!(buffer.lock().unwrap().len(), 7 * 960);
    }
}

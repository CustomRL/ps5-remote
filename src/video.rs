//! Video packets to H.264 frames, ported from chiaki-ng: the AV packet header
//! (takion.c, protocol v12) and frame assembly (videoreceiver.c, frameprocessor.c).
//! A frame arrives as numbered "units"; each source unit starts with a 2-byte
//! padding field, and the frame is the rest of the source units in order.

const TYPE_VIDEO: u8 = 2;
const TYPE_AUDIO: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Codec {
    H264,
    /// H.265 / HEVC: chiaki-ng's PS5 default; better quality at the same bitrate.
    H265,
}

impl Codec {
    /// RP-StreamingType in the ctrl request (chiaki: 1 = H.264, 2 = H.265 SDR).
    pub fn streaming_type(self) -> u32 {
        match self {
            Codec::H264 => 1,
            Codec::H265 => 2,
        }
    }

    /// "videoCodec" in the launch spec.
    pub fn launch_spec_name(self) -> &'static str {
        match self {
            Codec::H264 => "avc",
            Codec::H265 => "hevc",
        }
    }

    /// True if the frame contains a keyframe NAL unit: H.264 IDR (type 5) or an
    /// H.265 random access point (types 16-21). The start code 00 00 01 can't
    /// occur inside a NAL unit (emulation prevention), so a byte scan is exact.
    pub fn is_keyframe(self, frame: &[u8]) -> bool {
        frame.windows(4).any(|w| {
            w[..3] == [0, 0, 1]
                && match self {
                    Codec::H264 => w[3] & 0x1f == 5,
                    Codec::H265 => (16..=21).contains(&(w[3] >> 1 & 0x3f)),
                }
        })
    }
}

pub struct AvHeader {
    pub is_video: bool,
    /// DualSense haptics sent as audio; not for the speakers.
    pub is_haptics: bool,
    pub codec: u8,
    pub frame_index: u16,
    pub unit_index: u16,
    pub units_total: u16,
    pub units_fec: u16,
    pub key_pos: u32,
    pub adaptive_stream_index: u8,
    /// Where the (encrypted) unit data starts in the packet.
    pub data_offset: usize,
}

/// chiaki's av_packet_parse() for v12.
pub fn parse_av(packet: &[u8]) -> Option<AvHeader> {
    let packet_type = *packet.first()? & 0xf;
    let is_video = packet_type == TYPE_VIDEO;
    if !is_video && packet_type != TYPE_AUDIO {
        return None;
    }
    let av = &packet[1..];
    if av.len() < if is_video { 0x17 } else { 0x13 } + 1 {
        return None;
    }
    let dword = u32::from_be_bytes(av[4..8].try_into().unwrap());
    let (unit_index, units_total, units_fec) = if is_video {
        ((dword >> 21) & 0x7ff, ((dword >> 10) & 0x7ff) + 1, dword & 0x3ff)
    } else {
        ((dword >> 24) & 0xff, ((dword >> 16) & 0xff) + 1, dword & 0xffff)
    };
    let nalu_info_structs = packet[0] >> 4 & 1 == 1;
    let mut offset = 1 + 0x11 + if is_video { 3 } else { 1 };
    if nalu_info_structs {
        offset += 3;
    }
    if !is_video {
        offset += 1; // v12 audio: haptics flag byte
    }
    if offset >= packet.len() {
        return None;
    }
    Some(AvHeader {
        is_video,
        is_haptics: !is_video && packet[offset - 1] == 2,
        codec: av[8],
        frame_index: u16::from_be_bytes([av[2], av[3]]),
        unit_index: unit_index as u16,
        units_total: units_total as u16,
        units_fec: units_fec as u16,
        key_pos: u32::from_be_bytes(av[0xd..0x11].try_into().unwrap()),
        adaptive_stream_index: if is_video { av[0x13] >> 5 } else { 0 },
        data_offset: offset,
    })
}

/// a < b for 16-bit sequence numbers that wrap around.
pub fn seq_lt(a: u16, b: u16) -> bool {
    (b.wrapping_sub(a) as i16) > 0
}

#[derive(Debug, PartialEq)]
pub enum Assembled {
    Frame(Vec<u8>),
    /// Frames start..=end can't be shown; the PS5 should be told.
    Lost { start: u16, end: u16 },
}

#[derive(Default)]
pub struct Assembler {
    frame_index: Option<u16>,
    last_complete: Option<u16>,
    /// Source units first, then FEC units, as received (not padded).
    units: Vec<Option<Vec<u8>>>,
    source: usize,
    /// Full unit length that FEC works on: a source unit plus its padding.
    unit_size: usize,
    done: bool,
    /// Frames rebuilt from FEC units.
    pub recovered: u64,
}

fn padding(unit: &[u8]) -> usize {
    u16::from_be_bytes([unit[0], unit[1]]) as usize
}

impl Assembler {
    /// Takes one decrypted video unit. Returns a finished frame and/or a loss report.
    pub fn push(&mut self, h: &AvHeader, data: Vec<u8>) -> Vec<Assembled> {
        let mut out = Vec::new();
        if self.frame_index.is_some_and(|cur| seq_lt(h.frame_index, cur)) {
            return out; // a straggler from an older frame
        }
        let i = h.unit_index as usize;
        if self.frame_index != Some(h.frame_index) {
            if let Some(last) = self.last_complete {
                let expected = last.wrapping_add(1);
                if h.frame_index != expected {
                    out.push(Assembled::Lost { start: expected, end: h.frame_index.wrapping_sub(1) });
                }
            }
            self.frame_index = Some(h.frame_index);
            self.source = h.units_total.saturating_sub(h.units_fec) as usize;
            self.units = vec![None; h.units_total as usize];
            // Like chiaki, the first unit to arrive sets the size.
            self.unit_size = if i < self.source && data.len() >= 2 { data.len() + padding(&data) } else { data.len() };
            self.done = false;
        }
        let malformed = data.len() > self.unit_size || (i < self.source && data.len() < 2);
        if self.done || i >= self.units.len() || malformed || self.units[i].is_some() {
            return out;
        }
        self.units[i] = Some(data);

        let received = self.units.iter().filter(|u| u.is_some()).count();
        let complete = self.units[..self.source].iter().all(Option::is_some);
        if !complete && (received < self.source || !self.recover()) {
            return out;
        }
        let mut frame = Vec::new();
        for unit in self.units[..self.source].iter().flatten() {
            frame.extend_from_slice(&unit[2..]);
        }
        self.done = true;
        self.last_complete = self.frame_index;
        out.push(Assembled::Frame(frame));
        out
    }

    /// Rebuilds the missing source units from the FEC units (chiaki's
    /// chiaki_frame_processor_fec). Units are zero-padded to the full size first;
    /// a rebuilt unit's own padding field then says how long it really is.
    fn recover(&mut self) -> bool {
        let size = self.unit_size;
        let mut padded: Vec<Option<Vec<u8>>> = self
            .units
            .iter()
            .map(|u| u.as_ref().map(|u| [u.as_slice(), &vec![0; size - u.len()]].concat()))
            .collect();
        if !crate::fec::recover(&mut padded, self.source) {
            return false;
        }
        for (unit, rebuilt) in self.units[..self.source].iter_mut().zip(padded) {
            if unit.is_none() {
                let rebuilt = rebuilt.unwrap();
                let len = size.checked_sub(padding(&rebuilt)).filter(|&l| l >= 2).unwrap_or(2);
                *unit = Some(rebuilt[..len].to_vec());
            }
        }
        self.recovered += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(frame_index: u16, unit_index: u16, units_total: u16, units_fec: u16) -> AvHeader {
        AvHeader {
            is_video: true,
            is_haptics: false,
            codec: 0,
            frame_index,
            unit_index,
            units_total,
            units_fec,
            key_pos: 0,
            adaptive_stream_index: 0,
            data_offset: 0,
        }
    }

    #[test]
    fn finds_keyframes_per_codec() {
        let h264_idr = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9, 9];
        let h264_p = [0, 0, 0, 1, 0x41, 9, 9, 9];
        assert!(Codec::H264.is_keyframe(&h264_idr));
        assert!(!Codec::H264.is_keyframe(&h264_p));
        // H.265: VPS (32), SPS (33), PPS (34), then IDR_W_RADL (19); a trailing picture is type 1.
        let h265_idr = [0, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 1, 0, 0, 1, 0x44, 1, 0, 0, 1, 0x26, 1, 9];
        let h265_p = [0, 0, 0, 1, 0x02, 1, 9, 9];
        assert!(Codec::H265.is_keyframe(&h265_idr));
        assert!(!Codec::H265.is_keyframe(&h265_p));
    }

    #[test]
    fn parses_a_video_header() {
        let mut p = vec![0u8; 40];
        p[0] = 0x02;
        p[3..5].copy_from_slice(&7u16.to_be_bytes()); // frame index
        let dword: u32 = (3 << 21) | ((10 - 1) << 10) | 2; // unit 3 of 10, 2 of them FEC
        p[5..9].copy_from_slice(&dword.to_be_bytes());
        p[0xe..0x12].copy_from_slice(&0x1234u32.to_be_bytes()); // key position
        p[0x14] = 1 << 5; // adaptive stream 1
        let h = parse_av(&p).unwrap();
        assert!(h.is_video);
        assert_eq!((h.frame_index, h.unit_index, h.units_total, h.units_fec), (7, 3, 10, 2));
        assert_eq!((h.key_pos, h.adaptive_stream_index, h.data_offset), (0x1234, 1, 0x15));
        p[0] = 0x12; // NALU info structs: 3 more header bytes
        assert_eq!(parse_av(&p).unwrap().data_offset, 0x18);
        assert!(parse_av(&p[..10]).is_none());
    }

    #[test]
    fn assembles_frames_and_reports_gaps() {
        let mut a = Assembler::default();
        // Frame 1: two source units (arriving out of order) and one FEC unit.
        assert!(a.push(&header(1, 1, 3, 1), vec![0, 0, 3, 4]).is_empty());
        assert_eq!(a.push(&header(1, 0, 3, 1), vec![0, 0, 1, 2]), [Assembled::Frame(vec![1, 2, 3, 4])]);
        assert!(a.push(&header(1, 2, 3, 1), vec![0, 0, 7]).is_empty(), "FEC unit after completion is ignored");
        // Frame 2 never completes; frame 3 arrives.
        assert!(a.push(&header(2, 0, 2, 0), vec![0, 0, 5]).is_empty());
        let out = a.push(&header(3, 0, 1, 0), vec![0, 0, 6]);
        assert_eq!(out, [Assembled::Lost { start: 2, end: 2 }, Assembled::Frame(vec![6])]);
        // A late unit of frame 2 is dropped.
        assert!(a.push(&header(2, 1, 2, 0), vec![0, 0, 5]).is_empty());
        assert!(seq_lt(0xfffe, 1) && !seq_lt(1, 0xfffe));
    }

    #[test]
    fn rebuilds_lost_units_from_fec() {
        // Three source units of different lengths; each starts with its padding
        // to the full unit size of 6.
        let source = [vec![0, 0, 10, 11, 12, 13], vec![0, 2, 20, 21], vec![0, 1, 30, 31, 32]];
        let padded: Vec<Vec<u8>> = source.iter().map(|u| [u.as_slice(), &vec![0; 6 - u.len()]].concat()).collect();
        let parity = crate::fec::encode(&padded, 2);

        let mut a = Assembler::default();
        assert!(a.push(&header(5, 0, 5, 2), source[0].clone()).is_empty());
        assert!(a.push(&header(5, 3, 5, 2), parity[0].clone()).is_empty());
        // Units 1 and 2 are lost; the second FEC unit makes three of five.
        let out = a.push(&header(5, 4, 5, 2), parity[1].clone());
        assert_eq!(out, [Assembled::Frame(vec![10, 11, 12, 13, 20, 21, 30, 31, 32])]);
        assert_eq!(a.recovered, 1);
    }
}

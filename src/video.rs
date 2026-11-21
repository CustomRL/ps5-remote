//! Video packets to H.264 frames, ported from chiaki-ng: the AV packet header
//! (takion.c, protocol v12) and frame assembly (videoreceiver.c, frameprocessor.c).
//! A frame arrives as numbered "units"; each source unit starts with a 2-byte
//! padding field, and the frame is the rest of the source units in order.

const TYPE_VIDEO: u8 = 2;
const TYPE_AUDIO: u8 = 3;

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
    units: Vec<Option<Vec<u8>>>,
    done: bool,
}

impl Assembler {
    /// Takes one decrypted video unit. Returns a finished frame and/or a loss report.
    // ponytail: no FEC recovery; a frame missing any source unit is dropped and
    // reported. chiaki rebuilds it from the FEC units (Reed-Solomon, fec.c).
    pub fn push(&mut self, h: &AvHeader, data: Vec<u8>) -> Vec<Assembled> {
        let mut out = Vec::new();
        if self.frame_index.is_some_and(|cur| seq_lt(h.frame_index, cur)) {
            return out; // a straggler from an older frame
        }
        if self.frame_index != Some(h.frame_index) {
            if let Some(last) = self.last_complete {
                let expected = last.wrapping_add(1);
                if h.frame_index != expected {
                    out.push(Assembled::Lost { start: expected, end: h.frame_index.wrapping_sub(1) });
                }
            }
            let source = h.units_total.saturating_sub(h.units_fec) as usize;
            self.frame_index = Some(h.frame_index);
            self.units = vec![None; source];
            self.done = false;
        }
        let i = h.unit_index as usize;
        if self.done || i >= self.units.len() || data.len() < 2 || self.units[i].is_some() {
            return out; // FEC unit, duplicate, or malformed
        }
        self.units[i] = Some(data);
        if self.units.iter().all(Option::is_some) {
            let mut frame = Vec::new();
            for unit in self.units.iter().flatten() {
                frame.extend_from_slice(&unit[2..]);
            }
            self.done = true;
            self.last_complete = self.frame_index;
            out.push(Assembled::Frame(frame));
        }
        out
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
        assert_eq!(a.push(&header(1, 0, 3, 1), vec![0, 9, 1, 2]), [Assembled::Frame(vec![1, 2, 3, 4])]);
        assert!(a.push(&header(1, 2, 3, 1), vec![0, 0, 7]).is_empty(), "FEC unit after completion is ignored");
        // Frame 2 never completes; frame 3 arrives.
        assert!(a.push(&header(2, 0, 2, 0), vec![0, 0, 5]).is_empty());
        let out = a.push(&header(3, 0, 1, 0), vec![0, 0, 6]);
        assert_eq!(out, [Assembled::Lost { start: 2, end: 2 }, Assembled::Frame(vec![6])]);
        // A late unit of frame 2 is dropped.
        assert!(a.push(&header(2, 1, 2, 0), vec![0, 0, 5]).is_empty());
        assert!(seq_lt(0xfffe, 1) && !seq_lt(1, 0xfffe));
    }
}

//! Takion, the SCTP-like protocol the stream runs on (UDP 9296), ported from
//! chiaki-ng lib/src/takion.c. A packet is one type byte plus a body. Control
//! packets carry one chunk: tag, 4-byte MAC, key position, chunk type, flags,
//! length, payload. All integers are big-endian.

use crate::gkcrypt::GkCrypt;
use std::error::Error;
use std::io;
use std::net::{IpAddr, UdpSocket};
use std::time::{Duration, Instant};

pub const PORT: u16 = 9296;
const TYPE_CONTROL: u8 = 0;
pub const TYPE_FEEDBACK_HISTORY: u8 = 1;
const TYPE_VIDEO: u8 = 2;
const TYPE_AUDIO: u8 = 3;
const TYPE_CONGESTION: u8 = 5;
pub const TYPE_FEEDBACK_STATE: u8 = 6;
const CHUNK_DATA: u8 = 0;
const CHUNK_INIT: u8 = 1;
const CHUNK_INIT_ACK: u8 = 2;
const CHUNK_DATA_ACK: u8 = 3;
const CHUNK_COOKIE: u8 = 0xa;
const CHUNK_COOKIE_ACK: u8 = 0xb;
const A_RWND: u32 = 0x19000;
const STREAMS: u16 = 0x64;
const HEADER: usize = 16;

pub enum Packet {
    /// A data chunk (already acked). `data_type` 0 is protobuf.
    Data { data_type: u8, payload: Vec<u8> },
    /// A whole video or audio packet and its full key position; its unit data is still encrypted.
    Av(Vec<u8>, u64),
    /// A packet whose MAC didn't verify; dropped.
    BadMac,
    Other,
}

pub struct Takion {
    sock: UdpSocket,
    tag_local: u32,
    tag_remote: u32,
    seq_local: u32,
    key_pos_local: u64,
    /// The PS5's newest verified key position; see full_key_pos().
    key_pos_remote: u64,
    pub crypt_local: Option<GkCrypt>,
    pub crypt_remote: Option<GkCrypt>,
    /// Newest packet index seen for video and audio.
    last_av_index: [Option<u16>; 2],
    /// AV packets that never arrived, judged by index gaps.
    pub missing_av_packets: u64,
    last_recv_return: Option<Instant>,
    /// Longest time the thread spent away from the socket between reads.
    pub longest_away: Duration,
    /// Loopback socket whose datagrams also end recv()'s wait; see waker().
    wake: UdpSocket,
    /// A wake-up arrived and nobody has taken it yet; see take_woken().
    woken: bool,
    /// Everything received, headers included.
    pub bytes_received: u64,
    /// Our newest data chunk (TSN, when sent), until the PS5 acks it.
    rtt_probe: Option<(u32, Instant)>,
    /// How long the PS5 took to ack our latest acked data chunk: the network round trip.
    pub rtt: Option<Duration>,
}

/// Room for keyframe bursts. At 40 Mbit/s, Windows' 64 KB default (chiaki sets
/// 100 KB) overflowed and whole frames were lost.
const RECEIVE_BUFFER: i32 = 4 << 20;

fn set_receive_buffer(sock: &UdpSocket, bytes: i32) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{SO_RCVBUF, SOL_SOCKET, setsockopt};
    // SAFETY: a valid socket handle and a pointer to a live i32 of the stated size.
    let r = unsafe {
        setsockopt(sock.as_raw_socket() as usize, SOL_SOCKET, SO_RCVBUF, (&bytes as *const i32).cast(), 4)
    };
    if r != 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Waits until a socket has a datagram or `timeout` passes. The stream used to
/// wait with a socket read timeout (SO_RCVTIMEO), set thousands of times a
/// second; Microsoft documents a socket's state as indeterminate after such a
/// timeout, and a 60 s session died with os error 997 (ERROR_IO_PENDING).
fn wait_readable(socks: [&UdpSocket; 2], timeout: Duration) {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{POLLRDNORM, WSAPOLLFD, WSAPoll};
    let mut fds = socks.map(|s| WSAPOLLFD { fd: s.as_raw_socket() as usize, events: POLLRDNORM, revents: 0 });
    let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
    // SAFETY: two valid WSAPOLLFDs for the length of the call.
    unsafe { WSAPoll(fds.as_mut_ptr(), 2, ms) };
}

/// Receive errors that mean "nothing usable right now" rather than a dead stream.
fn transient(e: &io::Error) -> bool {
    const ERROR_IO_PENDING: i32 = 997;
    // ConnectionReset: Windows reports an earlier send's ICMP "port unreachable" here.
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::ConnectionReset)
        || e.raw_os_error() == Some(ERROR_IO_PENDING)
}

/// (MAC offset, key position offset) for packet types that carry them.
fn mac_offsets(packet_type: u8) -> Option<(usize, usize)> {
    match packet_type {
        TYPE_CONTROL => Some((5, 9)),
        TYPE_VIDEO | TYPE_AUDIO => Some((0xa, 0xe)),
        TYPE_CONGESTION => Some((7, 0xb)),
        _ => None,
    }
}

/// chiaki_takion_packet_mac(): GMAC over the packet with its MAC field zeroed
/// and, for control and congestion packets, its key position zeroed too.
/// Leaves the MAC field zeroed.
fn packet_mac(crypt: &GkCrypt, packet: &mut [u8], key_pos: u64) -> Option<[u8; 4]> {
    let (mac_off, pos_off) = mac_offsets(packet[0] & 0xf)?;
    if packet.len() < pos_off + 4 {
        return None;
    }
    packet[mac_off..mac_off + 4].fill(0);
    let hide_pos = matches!(packet[0] & 0xf, TYPE_CONTROL | TYPE_CONGESTION);
    let saved: [u8; 4] = packet[pos_off..pos_off + 4].try_into().unwrap();
    if hide_pos {
        packet[pos_off..pos_off + 4].fill(0);
    }
    let mac = crypt.gmac(key_pos, packet);
    packet[pos_off..pos_off + 4].copy_from_slice(&saved);
    Some(mac)
}

/// Packets carry only the low 32 bits of the PS5's key position, which passes
/// 2^32 after 15-30 minutes of play. Like chiaki_key_state_request_pos(), take
/// the position with those low bits nearest the last verified one.
fn full_key_pos(prev: u64, low: u32) -> u64 {
    let step = low.wrapping_sub(prev as u32) as i32 as i64;
    prev.checked_add_signed(step).unwrap_or(low as u64)
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes(b[..4].try_into().unwrap())
}

impl Takion {
    /// UDP socket plus the INIT / INIT_ACK / COOKIE / COOKIE_ACK handshake.
    pub fn connect(ps5: IpAddr) -> Result<Self, Box<dyn Error>> {
        let sock = UdpSocket::bind(if ps5.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
        sock.connect((ps5, PORT))?;
        set_receive_buffer(&sock, RECEIVE_BUFFER)?;
        let tag_local = getrandom::u32()?;
        let mut t = Takion::new(sock, tag_local)?;

        let mut init = t.header(0, CHUNK_INIT, 0, 0x10);
        init.extend(tag_local.to_be_bytes());
        init.extend(A_RWND.to_be_bytes());
        init.extend(STREAMS.to_be_bytes());
        init.extend(STREAMS.to_be_bytes());
        init.extend(t.seq_local.to_be_bytes());
        let ack = t.exchange(&init, CHUNK_INIT_ACK)?;
        if ack.len() != 0x30 {
            return Err("PS5 sent a malformed INIT_ACK".into());
        }
        t.tag_remote = be32(&ack);
        let (out_streams, in_streams) = (u16::from_be_bytes([ack[8], ack[9]]), u16::from_be_bytes([ack[10], ack[11]]));
        if t.tag_remote == 0 || out_streams == 0 || out_streams > STREAMS || in_streams < STREAMS {
            return Err("PS5 sent unusable INIT_ACK parameters".into());
        }

        let mut cookie = t.header(0, CHUNK_COOKIE, 0, 0x20);
        cookie.extend_from_slice(&ack[0x10..0x30]);
        t.exchange(&cookie, CHUNK_COOKIE_ACK)?;
        // From here on recv() waits with WSAPoll instead of a socket timeout; see there.
        t.sock.set_read_timeout(None)?;
        t.sock.set_nonblocking(true)?;
        Ok(t)
    }

    fn new(sock: UdpSocket, tag_local: u32) -> io::Result<Self> {
        let wake = UdpSocket::bind("127.0.0.1:0")?;
        wake.set_nonblocking(true)?;
        Ok(Takion {
            sock,
            tag_local,
            tag_remote: 0,
            seq_local: tag_local,
            key_pos_local: 0,
            key_pos_remote: 0,
            crypt_local: None,
            crypt_remote: None,
            last_av_index: [None; 2],
            missing_av_packets: 0,
            last_recv_return: None,
            longest_away: Duration::ZERO,
            wake,
            woken: false,
            bytes_received: 0,
            rtt_probe: None,
            rtt: None,
        })
    }

    /// Whether a waker() datagram arrived since the last call. Kept until taken:
    /// recv() may return a stream packet that arrived at the same time instead.
    pub fn take_woken(&mut self) -> bool {
        std::mem::take(&mut self.woken)
    }

    /// A socket whose datagrams end recv()'s wait at once. The DualSense thread
    /// sends one with each new input; otherwise the input waits for the stream's
    /// next packet or a Windows timer tick (every 15.6 ms by default).
    pub fn waker(&self) -> io::Result<UdpSocket> {
        let waker = UdpSocket::bind("127.0.0.1:0")?;
        waker.connect(self.wake.local_addr()?)?;
        Ok(waker)
    }

    /// Sends a handshake packet and returns the payload of the expected reply.
    /// Like chiaki: up to 3 tries, other packets are ignored.
    fn exchange(&mut self, packet: &[u8], want: u8) -> Result<Vec<u8>, Box<dyn Error>> {
        self.sock.set_read_timeout(Some(Duration::from_secs(2)))?;
        for _ in 0..3 {
            self.sock.send(packet)?;
            let mut buf = [0u8; 1500];
            loop {
                let n = match self.sock.recv(&mut buf) {
                    Ok(n) => n,
                    Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => break,
                    Err(e) => return Err(e.into()),
                };
                if let Some((chunk, _, payload)) = self.parse_control(&buf[..n]) {
                    if chunk == want {
                        return Ok(payload.to_vec());
                    }
                }
            }
        }
        Err(format!("PS5 did not answer the stream handshake (waiting for chunk {want:#x})").into())
    }

    /// Control packet -> (chunk type, chunk flags, payload), if it's addressed to us.
    fn parse_control<'a>(&self, packet: &'a [u8]) -> Option<(u8, u8, &'a [u8])> {
        if packet.len() < 1 + HEADER || packet[0] & 0xf != TYPE_CONTROL || be32(&packet[1..]) != self.tag_local {
            return None;
        }
        let len = u16::from_be_bytes([packet[15], packet[16]]) as usize;
        if packet.len() - 1 != len + 0xc || len < 4 {
            return None;
        }
        Some((packet[13], packet[14], &packet[1 + HEADER..]))
    }

    fn header(&self, key_pos: u64, chunk: u8, flags: u8, payload_len: usize) -> Vec<u8> {
        let mut p = vec![TYPE_CONTROL];
        p.extend(self.tag_remote.to_be_bytes());
        p.extend([0; 4]); // MAC, filled in by send()
        p.extend((key_pos as u32).to_be_bytes());
        p.push(chunk);
        p.push(flags);
        p.extend(((payload_len + 4) as u16).to_be_bytes());
        p
    }

    /// chiaki_takion_crypt_advance_key_pos(), including its odd rounding
    /// (size + size % 16). Positions only count once encryption is up.
    fn advance_key_pos(&mut self, size: usize) -> u64 {
        if self.crypt_local.is_none() {
            return 0;
        }
        let pos = self.key_pos_local;
        self.key_pos_local += (size + size % 16) as u64;
        pos
    }

    /// Sends one datagram. A full send buffer just drops it, as the network would.
    fn send_raw(&self, packet: &[u8]) -> io::Result<()> {
        match self.sock.send(packet) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(e) => Err(io::Error::new(e.kind(), format!("stream send: {e}"))),
        }
    }

    fn send(&self, mut packet: Vec<u8>, key_pos: u64) -> io::Result<()> {
        if let Some(crypt) = &self.crypt_local {
            if let Some(mac) = packet_mac(crypt, &mut packet, key_pos) {
                let (off, _) = mac_offsets(packet[0] & 0xf).unwrap();
                packet[off..off + 4].copy_from_slice(&mac);
            }
        }
        self.send_raw(&packet)
    }

    /// A data chunk. `first` chunks carry a data-type byte (0 = protobuf);
    /// continuation chunks of a split message don't. Flags 1 marks the last chunk.
    pub fn send_data(&mut self, first: bool, flags: u8, channel: u16, data: &[u8]) -> io::Result<()> {
        let key_pos = self.advance_key_pos(data.len());
        let head = if first { 9 } else { 8 };
        let mut p = self.header(key_pos, CHUNK_DATA, flags, head + data.len());
        p.extend(self.seq_local.to_be_bytes());
        self.rtt_probe = Some((self.seq_local, Instant::now()));
        self.seq_local = self.seq_local.wrapping_add(1);
        p.extend(channel.to_be_bytes());
        p.extend([0, 0]);
        if first {
            p.push(0);
        }
        p.extend_from_slice(data);
        self.send(p, key_pos)
    }

    fn send_data_ack(&mut self, seq: u32) -> io::Result<()> {
        let key_pos = self.advance_key_pos(1 + HEADER + 0xc);
        let mut p = self.header(key_pos, CHUNK_DATA_ACK, 0, 0xc);
        p.extend(seq.to_be_bytes());
        p.extend(A_RWND.to_be_bytes());
        p.extend([0; 4]); // no gap blocks, no duplicates
        self.send(p, key_pos)
    }

    /// How many video/audio packets arrived and were lost since the last report.
    pub fn send_congestion(&mut self, received: u16, lost: u16) -> io::Result<()> {
        let key_pos = self.advance_key_pos(0xf);
        let mut p = vec![TYPE_CONGESTION, 0, 0];
        p.extend(received.to_be_bytes());
        p.extend(lost.to_be_bytes());
        p.extend([0; 4]); // MAC
        p.extend((key_pos as u32).to_be_bytes());
        self.send(p, key_pos)
    }

    /// Controller input (chiaki's takion_send_feedback_packet): a 12-byte header
    /// (type, u16 sequence, event count - 1, key position, MAC), then the payload
    /// encrypted at key position + 16. Dropped until encryption is up.
    pub fn send_feedback(&mut self, packet_type: u8, seq: u16, count_minus_one: u8, payload: &[u8]) -> io::Result<()> {
        if self.crypt_local.is_none() {
            return Ok(());
        }
        let key_pos = self.advance_key_pos(payload.len() + 16);
        let crypt = self.crypt_local.as_ref().unwrap();
        let mut p = vec![packet_type];
        p.extend(seq.to_be_bytes());
        p.push(count_minus_one);
        p.extend((key_pos as u32).to_be_bytes());
        p.extend([0; 4]);
        let mut enc = payload.to_vec();
        crypt.decrypt(key_pos + 16, &mut enc); // XOR with the keystream, so it encrypts
        p.extend(enc);
        let mac = crypt.gmac(key_pos, &p);
        p[8..12].copy_from_slice(&mac);
        self.send_raw(&p)
    }

    /// One datagram, or None after `timeout`. Data chunks are acked here.
    pub fn recv(&mut self, timeout: Duration) -> Result<Option<Packet>, Box<dyn Error>> {
        if let Some(t) = self.last_recv_return {
            self.longest_away = self.longest_away.max(t.elapsed());
        }
        let mut buf = vec![0u8; 2048];
        let mut waited = false;
        let n = loop {
            match self.sock.recv(&mut buf) {
                Ok(n) => break n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && !waited => {
                    wait_readable([&self.sock, &self.wake], timeout);
                    while self.wake.recv(&mut [0; 64]).is_ok() {
                        self.woken = true;
                    }
                    waited = true;
                }
                Err(e) if transient(&e) => {
                    self.last_recv_return = Some(Instant::now());
                    return Ok(None);
                }
                Err(e) => return Err(format!("stream receive: {e}").into()),
            }
        };
        self.last_recv_return = Some(Instant::now());
        self.bytes_received += n as u64;
        let packet = &mut buf[..n];
        if packet.is_empty() {
            return Ok(Some(Packet::Other));
        }
        let packet_type = packet[0] & 0xf;
        if matches!(packet_type, TYPE_VIDEO | TYPE_AUDIO) && packet.len() >= 3 {
            // Count gaps in each type's packet index as packets arrive, so loss on
            // the network can be told apart from loss in our own processing.
            let index = u16::from_be_bytes([packet[1], packet[2]]);
            let last = &mut self.last_av_index[(packet_type == TYPE_AUDIO) as usize];
            if let Some(prev) = *last {
                let step = index.wrapping_sub(prev);
                if step == 0 || step >= 0x8000 {
                    // duplicate or late: not a gap, and not the newest
                } else {
                    self.missing_av_packets += step as u64 - 1;
                    *last = Some(index);
                }
            } else {
                *last = Some(index);
            }
        }
        let mut key_pos = 0;
        if let (Some(crypt), Some((mac_off, pos_off))) = (&self.crypt_remote, mac_offsets(packet_type)) {
            if packet.len() < pos_off + 4 {
                return Ok(Some(Packet::BadMac));
            }
            key_pos = full_key_pos(self.key_pos_remote, be32(&packet[pos_off..]));
            let got: [u8; 4] = packet[mac_off..mac_off + 4].try_into().unwrap();
            if packet_mac(crypt, packet, key_pos) != Some(got) {
                return Ok(Some(Packet::BadMac));
            }
            self.key_pos_remote = key_pos;
        }
        match packet_type {
            TYPE_VIDEO | TYPE_AUDIO => Ok(Some(Packet::Av(packet.to_vec(), key_pos))),
            TYPE_CONTROL => {
                let Some((chunk, _, payload)) = self.parse_control(packet) else {
                    return Ok(Some(Packet::Other));
                };
                // A DATA_ACK starts with the newest TSN the PS5 has.
                if chunk == CHUNK_DATA_ACK && payload.len() >= 4 {
                    if let Some((_, sent)) = self.rtt_probe.filter(|&(tsn, _)| tsn == be32(payload)) {
                        self.rtt = Some(sent.elapsed());
                        self.rtt_probe = None;
                    }
                }
                if chunk != CHUNK_DATA || payload.len() < 9 {
                    return Ok(Some(Packet::Other));
                }
                // ponytail: acks each chunk as it arrives and hands it on unordered;
                // chiaki reorders by sequence number first. Fine on a quiet LAN.
                let (seq, data_type, data) = (be32(payload), payload[8], payload[9..].to_vec());
                self.send_data_ack(seq)?;
                Ok(Some(Packet::Data { data_type, payload: data }))
            }
            _ => Ok(Some(Packet::Other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A video packet as the PS5 sends it at `key_pos`: the position's low 32 bits plus the MAC.
    fn video_packet(crypt: &GkCrypt, key_pos: u64) -> Vec<u8> {
        let mut p = vec![TYPE_VIDEO; 0x20];
        p[0xe..0x12].copy_from_slice(&(key_pos as u32).to_be_bytes());
        let mac = packet_mac(crypt, &mut p, key_pos).unwrap();
        p[0xa..0xe].copy_from_slice(&mac);
        p
    }

    /// A Takion connected to a stand-in PS5 socket on loopback.
    fn takion_and_ps5() -> (Takion, UdpSocket) {
        let (ps5, sock) = (UdpSocket::bind("127.0.0.1:0").unwrap(), UdpSocket::bind("127.0.0.1:0").unwrap());
        ps5.connect(sock.local_addr().unwrap()).unwrap();
        sock.connect(ps5.local_addr().unwrap()).unwrap();
        sock.set_nonblocking(true).unwrap();
        (Takion::new(sock, 0).unwrap(), ps5)
    }

    // Controller input waited for recv() to return: until the stream's next packet
    // or a Windows timer tick, 7 ms on average and up to 18 ms in a live session.
    #[test]
    fn a_waker_ends_the_wait_at_once() {
        let (mut t, _ps5) = takion_and_ps5();
        let waker = t.waker().unwrap();
        waker.send(&[0]).unwrap();
        let start = Instant::now();
        assert!(t.recv(Duration::from_secs(5)).unwrap().is_none());
        assert!(start.elapsed() < Duration::from_millis(500), "took {:?}", start.elapsed());
        assert!(t.take_woken());
        // A plain timeout isn't a wake-up (the session's 5 s STREAMINFO wait ended
        // after 50 ms when they looked the same), and the next wait doesn't spin.
        let start = Instant::now();
        assert!(t.recv(Duration::from_millis(100)).unwrap().is_none());
        assert!(start.elapsed() >= Duration::from_millis(80), "took {:?}", start.elapsed());
        assert!(!t.take_woken());
    }

    #[test]
    fn times_the_round_trip_of_a_data_chunk() {
        let (mut t, ps5) = takion_and_ps5();
        t.send_data(true, 1, 1, b"heartbeat").unwrap();
        let mut sent = [0u8; 64];
        ps5.recv(&mut sent).unwrap();
        let tsn = be32(&sent[1 + HEADER..]);
        // The PS5's DATA_ACK: our tag, MAC and key position, chunk header, then the TSN.
        let ack = |tsn: u32| [&[TYPE_CONTROL][..], &[0; 12], &[CHUNK_DATA_ACK, 0, 0, 0x10], &tsn.to_be_bytes(), &[0; 8]].concat();
        ps5.send(&ack(tsn.wrapping_add(7))).unwrap();
        t.recv(Duration::from_secs(1)).unwrap();
        assert!(t.rtt.is_none(), "an ack for another chunk isn't a round trip");
        ps5.send(&ack(tsn)).unwrap();
        t.recv(Duration::from_secs(1)).unwrap();
        assert!(t.rtt.is_some_and(|rtt| rtt < Duration::from_secs(1)));
    }

    // Sessions froze after 15-30 minutes of play: the PS5's key position passed
    // 2^32 bytes and every packet after that failed its MAC.
    #[test]
    fn accepts_packets_past_4_gb_of_stream() {
        let (mut t, ps5) = takion_and_ps5();
        t.crypt_remote = Some(GkCrypt::new(3, &[1; 16], &[2; 32]));
        let crypt = GkCrypt::new(3, &[1; 16], &[2; 32]);
        // Steps under 2^31, a crossing of 2^32, and a late packet from before it.
        for key_pos in [0, 0x7000_0000, 0xe000_0000, 0x1_0000_0010, 0xffff_ff00, 0x1_5000_0000] {
            ps5.send(&video_packet(&crypt, key_pos)).unwrap();
            let got = t.recv(Duration::from_secs(1)).unwrap();
            assert!(matches!(got, Some(Packet::Av(_, pos)) if pos == key_pos), "key position {key_pos:#x} was rejected");
        }
    }
}

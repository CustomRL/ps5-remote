//! The stream connection on top of Takion, ported from chiaki-ng
//! lib/src/streamconnection.c: we send BIG (launch spec and our ECDH key), the
//! PS5 answers BANG (its key), then STREAMINFO, which we ack. After that the
//! PS5 streams video and audio. We send a heartbeat every second and end with
//! DISCONNECT, which is what lets the PS5 close the session at once.

use crate::audio::{self, Audio};
use crate::dualsense;
use crate::haptics::Haptics;
use crate::ecdh::Ecdh;
use crate::feedback::{ControllerState, Feedback, Out};
use crate::gkcrypt::GkCrypt;
use crate::protobuf::{self as pb, Value, field_bytes, field_varint};
use crate::rpcrypt::RpCrypt;
use crate::takion::{self, Packet, Takion};
use crate::video::{self, Assembled, Assembler, Codec};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use std::error::Error;
use std::net::IpAddr;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

// TakionMessage.type values from takion.proto.
pub const MSG_BIG: u64 = 0;
pub const MSG_BANG: u64 = 1;
pub const MSG_HEARTBEAT: u64 = 3;
const MSG_CORRUPTFRAME: u64 = 5;
pub const MSG_DISCONNECT: u64 = 8;
pub const MSG_STREAMINFO: u64 = 13;
pub const MSG_STREAMINFOACK: u64 = 14;
pub const MSG_CONTROLLERCONNECTION: u64 = 21;
const MSG_IDRREQUEST: u64 = 25;
/// ControllerConnectionPayload.ControllerType.DUALSENSE
const CONTROLLER_DUALSENSE: u64 = 6;

/// Takion protocol version chiaki uses for a PS5.
const CLIENT_VERSION: u64 = 12;
/// chiaki's fallback values when it skips its MTU/RTT probe ("senkusha").
const MTU: usize = 1454;
const RTT_MS: u32 = 1;
const CONGESTION_INTERVAL: Duration = Duration::from_millis(200);

/// chiaki-ng lib/src/launchspec.c with the PS5 extras, for 1080p60 (H.264 or H.265) at
/// 100 Mbit/s (chiaki-ng's slider allows 2-100). At chiaki's default of 15 the
/// PS5 sent only ~3 Mbit/s on a still menu and it looked blocky; at 40 it sent ~6,
/// and ~22 in motion; at 60, 28-39 in motion and water still smeared. Needs a
/// loss-free (wired) link; reported loss makes the PS5 back off.
const LAUNCH_SPEC: &str = r#"{"sessionId":"sessionId4321","streamResolutions":[{"resolution":{"width":1920,"height":1080},"maxFps":60,"score":10}],"network":{"bwKbpsSent":100000,"bwLoss":0.001000,"mtu":@MTU@,"rtt":@RTT@,"ports":[53,2053]},"slotId":1,"appSpecification":{"minFps":30,"minBandwidth":0,"extTitleId":"ps3","version":1,"timeLimit":1,"startTimeout":100,"afkTimeout":100,"afkTimeoutDisconnect":100},"konan":{"ps3AccessToken":"accessToken","ps3RefreshToken":"refreshToken"},"requestGameSpecification":{"model":"bravia_tv","platform":"android","audioChannels":"5.1","language":"sp","acceptButton":"X","connectedControllers":["xinput","ds3","ds4"],"yuvCoefficient":"bt601","videoEncoderProfile":"hw4.1","audioEncoderProfile":"audio1","adaptiveStreamMode": "resize"},"userProfile":{"onlineId":"psnId","npId":"npId","region":"US","languagesUsed":["en","jp"]},"videoCodec":"@CODEC@","dynamicRange":"SDR","handshakeKey":"@KEY@"}"#;

pub struct Stream {
    takion: Takion,
    feedback: Feedback,
    last_congestion: Instant,
    av_since_report: u16,
    missing_at_report: u64,
    pub av_packets: u64,
    pub bad_macs: u64,
    video: Assembler,
    /// H.264 SPS/PPS for each adaptive stream, from STREAMINFO.
    video_headers: Vec<Vec<u8>>,
    header_sent_for: Option<u8>,
    last_idr_request: Option<Instant>,
    /// Finished H.264 frames go here.
    pub video_out: Option<Sender<Vec<u8>>>,
    /// From STREAMINFO; None if it was missing or unreadable.
    pub audio_header: Option<audio::Header>,
    /// Plays audio packets when set.
    pub audio: Option<Audio>,
    /// Plays haptics packets when set.
    pub haptics: Option<Haptics>,
    /// Rumble, trigger-effect and light commands for the controller go here.
    pub pad_out: Option<Sender<dualsense::Output>>,
    /// The lights last sent: the PS5 repeats pad info, and only changes go to the controller.
    lights: Option<dualsense::Output>,
    /// Haptics frames and controller commands received, for the stats line.
    pub haptic_frames: u64,
    pub controller_commands: u64,
    pub frames: u64,
    pub frames_lost: u64,
    /// H.264 bytes received, to measure the bitrate the PS5 actually sends.
    pub video_bytes: u64,
}

/// A controller command in a non-protobuf data message (chiaki-ng
/// streamconnection.c): type 7 is rumble [?, left, right]; type 11 is trigger
/// effects [?, left type, right type, ?, ?, left params x10, right params x10];
/// type 9 is pad info, whose player index and light bar colour sit at 8 and
/// 9..12 in its 25-byte form, or 0 and 1..4 in its 17-byte form.
fn controller_message(data_type: u8, p: &[u8]) -> Option<dualsense::Output> {
    const RUMBLE: u8 = 7;
    const PAD_INFO: u8 = 9;
    const TRIGGER_EFFECTS: u8 = 11;
    let lights = |i: usize| dualsense::Output::Lights { rgb: p[i + 1..i + 4].try_into().unwrap(), player: Some(p[i]) };
    match data_type {
        RUMBLE if p.len() >= 3 => Some(dualsense::Output::Rumble { left: p[1], right: p[2] }),
        PAD_INFO if p.len() == 25 => Some(lights(8)),
        PAD_INFO if p.len() == 17 => Some(lights(0)),
        TRIGGER_EFFECTS if p.len() >= 25 => Some(dualsense::Output::Triggers {
            left: (p[1], p[5..15].try_into().unwrap()),
            right: (p[2], p[15..25].try_into().unwrap()),
        }),
        _ => None,
    }
}

/// (received, lost) for a congestion report. Like chiaki, reported loss is capped
/// at 5% (its default packet_loss_reported_max) so one bad burst can't crash the bitrate.
fn congestion_report(received: u64, lost: u64) -> (u16, u16) {
    let total = received + lost;
    let lost = lost.min(total / 20);
    ((total - lost).min(u16::MAX as u64) as u16, lost.min(u16::MAX as u64) as u16)
}

/// The video header of each ResolutionPayload in a STREAMINFO message.
fn video_headers(raw: &[u8]) -> Vec<Vec<u8>> {
    let info = pb::parse(raw).and_then(|f| pb::get_bytes(&f, 15).and_then(pb::parse)).unwrap_or_default();
    info.iter()
        .filter_map(|(field, v)| match v {
            Value::Bytes(b) if *field == 1 => pb::parse(b),
            _ => None,
        })
        .filter_map(|res| pb::get_bytes(&res, 3).map(<[u8]>::to_vec))
        .collect()
}

/// TakionMessage { type, <payload field>: payload }.
fn message(msg_type: u64, payload: Option<(u32, &[u8])>) -> Vec<u8> {
    let mut m = Vec::new();
    field_varint(&mut m, 1, msg_type);
    if let Some((field, bytes)) = payload {
        field_bytes(&mut m, field, bytes);
    }
    m
}

/// The reason string of a DISCONNECT message.
pub fn disconnect_reason(raw: &[u8]) -> String {
    let fields = pb::parse(raw).unwrap_or_default();
    let reason = pb::get_bytes(&fields, 10).and_then(pb::parse).and_then(|f| pb::get_bytes(&f, 1).map(<[u8]>::to_vec));
    String::from_utf8_lossy(&reason.unwrap_or_default()).into_owned()
}

impl Stream {
    /// Runs the whole setup: Takion handshake, BIG/BANG, STREAMINFO.
    /// `rpcrypt` is the session's ctrl crypt (it encrypts the launch spec).
    pub fn start(ps5: IpAddr, rpcrypt: &RpCrypt, session_id: &str, codec: Codec) -> Result<Self, Box<dyn Error>> {
        let mut s = Stream {
            takion: Takion::connect(ps5)?,
            feedback: Feedback::new(),
            last_congestion: Instant::now(),
            av_since_report: 0,
            missing_at_report: 0,
            av_packets: 0,
            bad_macs: 0,
            video: Assembler::default(),
            video_headers: Vec::new(),
            header_sent_for: None,
            last_idr_request: None,
            video_out: None,
            audio_header: None,
            audio: None,
            haptics: None,
            pad_out: None,
            lights: None,
            haptic_frames: 0,
            controller_commands: 0,
            frames: 0,
            frames_lost: 0,
            video_bytes: 0,
        };
        let mut handshake_key = [0u8; 16];
        getrandom::fill(&mut handshake_key)?;
        let ecdh = Ecdh::new()?;
        s.send_big(rpcrypt, session_id, &handshake_key, &ecdh, codec)?;

        let mut streaminfo = None;
        let bang = loop {
            let (msg_type, raw) = s.expect_message("BANG")?;
            match msg_type {
                MSG_BANG => break raw,
                MSG_STREAMINFO => streaminfo = Some(raw),
                _ => {}
            }
        };
        let fields = pb::parse(&bang).ok_or("PS5 sent a malformed BANG")?;
        let bang = pb::parse(pb::get_bytes(&fields, 3).ok_or("BANG has no payload")?).ok_or("malformed BANG payload")?;
        if pb::get_varint(&bang, 4) != Some(1) {
            return Err("PS5 rejected our protocol version (BANG version_accepted = false)".into());
        }
        if pb::get_varint(&bang, 3) != Some(1) {
            return Err("PS5 rejected our key (BANG encrypted_key_accepted = false)".into());
        }
        let remote_key = pb::get_bytes(&bang, 8).ok_or("BANG has no ECDH key")?;
        let secret = ecdh.shared_secret(remote_key)?;
        s.takion.crypt_local = Some(GkCrypt::new(2, &handshake_key, &secret));
        s.takion.crypt_remote = Some(GkCrypt::new(3, &handshake_key, &secret));

        let streaminfo = loop {
            if let Some(raw) = streaminfo.take() {
                break raw;
            }
            let (msg_type, raw) = s.expect_message("STREAMINFO")?;
            if msg_type == MSG_STREAMINFO {
                streaminfo = Some(raw);
            }
        };
        s.video_headers = video_headers(&streaminfo);
        s.audio_header = pb::parse(&streaminfo)
            .and_then(|f| pb::get_bytes(&f, 15).and_then(pb::parse))
            .and_then(|info| pb::get_bytes(&info, 2).and_then(audio::parse_header));
        if s.video_headers.is_empty() {
            return Err("STREAMINFO had no video header".into());
        }
        s.takion.send_data(true, 1, 9, &message(MSG_STREAMINFOACK, None))?;

        // Tell the PS5 a DualSense is plugged in (chiaki sends this right after the ack).
        let mut controller = Vec::new();
        field_varint(&mut controller, 2, 1); // connected
        field_varint(&mut controller, 3, CONTROLLER_DUALSENSE);
        s.takion.send_data(true, 1, 1, &message(MSG_CONTROLLERCONNECTION, Some((22, &controller))))?;
        Ok(s)
    }

    /// Sends whatever input packets a new controller state calls for.
    /// (Bytes received so far, the newest network round trip.)
    pub fn link_stats(&self) -> (u64, Option<Duration>) {
        (self.takion.bytes_received, self.takion.rtt)
    }

    /// See Takion::waker.
    pub fn waker(&self) -> std::io::Result<std::net::UdpSocket> {
        self.takion.waker()
    }

    pub fn set_controller(&mut self, state: ControllerState) -> Result<(), Box<dyn Error>> {
        let out = self.feedback.update(state);
        self.send_feedback(out)
    }

    fn send_feedback(&mut self, out: Vec<Out>) -> Result<(), Box<dyn Error>> {
        for o in out {
            match o {
                Out::State(seq, payload) => self.takion.send_feedback(takion::TYPE_FEEDBACK_STATE, seq, 0, &payload)?,
                Out::History(seq, count, payload) => {
                    self.takion.send_feedback(takion::TYPE_FEEDBACK_HISTORY, seq, count.saturating_sub(1), &payload)?
                }
            }
        }
        Ok(())
    }

    fn send_big(&mut self, rpcrypt: &RpCrypt, session_id: &str, handshake_key: &[u8; 16], ecdh: &Ecdh, codec: Codec) -> Result<(), Box<dyn Error>> {
        let json = LAUNCH_SPEC
            .replace("@MTU@", &MTU.to_string())
            .replace("@RTT@", &RTT_MS.to_string())
            .replace("@KEY@", &B64.encode(handshake_key))
            .replace("@CODEC@", codec.launch_spec_name());
        // chiaki encrypts zeros (JSON length + its trailing NUL) and XORs the JSON in.
        let mut spec = vec![0u8; json.len() + 1];
        rpcrypt.encrypt(0, &mut spec);
        spec.iter_mut().zip(json.bytes()).for_each(|(s, j)| *s ^= j);

        let (pub_key, sig) = ecdh.public_key_and_sig(handshake_key);
        let mut big = Vec::new();
        field_varint(&mut big, 1, CLIENT_VERSION);
        field_bytes(&mut big, 2, session_id.as_bytes());
        field_bytes(&mut big, 3, B64.encode(&spec).as_bytes());
        field_bytes(&mut big, 4, &[0; 4]); // encrypted_key: chiaki sends 4 zero bytes
        field_bytes(&mut big, 5, &pub_key);
        field_bytes(&mut big, 6, &sig);
        let msg = message(MSG_BIG, Some((2, &big)));

        // Split like chiaki: the first chunk has room for 26 bytes of overhead, later ones 25.
        let mtu = MTU - 50;
        let mut rest = &msg[..];
        let mut first = true;
        while mtu < rest.len() + if first { 26 } else { 25 } {
            let (chunk, tail) = rest.split_at(mtu - if first { 26 } else { 25 });
            self.takion.send_data(first, 0, 1, chunk)?;
            rest = tail;
            first = false;
        }
        Ok(self.takion.send_data(first, 1, 1, rest)?)
    }

    /// Waits up to 5 s (chiaki's timeout) for the next protobuf message.
    /// A DISCONNECT from the PS5 becomes an error.
    fn expect_message(&mut self, what: &str) -> Result<(u64, Vec<u8>), Box<dyn Error>> {
        match self.next_message(Duration::from_secs(5))? {
            Some((MSG_DISCONNECT, raw)) => Err(format!("PS5 disconnected: {}", disconnect_reason(&raw)).into()),
            Some(m) => Ok(m),
            None => Err(format!("timed out waiting for {what}").into()),
        }
    }

    /// Next protobuf message as (type, raw bytes), or None after `timeout` or a
    /// datagram on a waker().
    /// Counts video/audio packets and sends congestion reports meanwhile.
    pub fn next_message(&mut self, timeout: Duration) -> Result<Option<(u64, Vec<u8>)>, Box<dyn Error>> {
        let deadline = Instant::now() + timeout;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            if self.takion.take_woken() {
                return Ok(None); // controller input to send
            }
            let due = self.feedback.tick();
            self.send_feedback(due)?;
            if self.last_congestion.elapsed() >= CONGESTION_INTERVAL {
                // Real loss lets the PS5 lower its bitrate. Reporting none kept it
                // sending 24 Mbit/s into ~3.7% loss on the dev LAN.
                let lost = self.takion.missing_av_packets - self.missing_at_report;
                self.missing_at_report = self.takion.missing_av_packets;
                let (received, lost) = congestion_report(self.av_since_report as u64, lost);
                self.takion.send_congestion(received, lost)?;
                self.av_since_report = 0;
                self.last_congestion = Instant::now();
            }
            let wait = left.min(Duration::from_millis(50)).max(Duration::from_millis(1));
            match self.takion.recv(wait)? {
                Some(Packet::Data { data_type: 0, payload }) => {
                    let fields = pb::parse(&payload).ok_or("PS5 sent a malformed protobuf message")?;
                    let msg_type = pb::get_varint(&fields, 1).ok_or("PS5 message has no type")?;
                    return Ok(Some((msg_type, payload)));
                }
                Some(Packet::Data { data_type, payload }) => {
                    let Some(out) = controller_message(data_type, &payload) else { continue };
                    if let dualsense::Output::Lights { player, .. } = out {
                        if self.lights.as_ref() == Some(&out) {
                            continue;
                        }
                        if !matches!(self.lights, Some(dualsense::Output::Lights { player: p, .. }) if p == player) {
                            println!("Controller: the PS5 calls it player {}.", player.unwrap_or(0));
                        }
                        self.lights = Some(out.clone());
                    }
                    if let Some(pad) = &self.pad_out {
                        self.controller_commands += 1;
                        let _ = pad.send(out);
                    }
                }
                Some(Packet::Av(packet, key_pos)) => {
                    self.av_packets += 1;
                    self.av_since_report = self.av_since_report.saturating_add(1);
                    self.handle_av(&packet, key_pos)?;
                }
                Some(Packet::BadMac) => self.bad_macs += 1,
                _ => {}
            }
        }
        Ok(None)
    }

    /// Decrypts an AV packet's data; audio goes to playback, video to frame assembly.
    fn handle_av(&mut self, packet: &[u8], key_pos: u64) -> Result<(), Box<dyn Error>> {
        let (Some(h), Some(crypt)) = (video::parse_av(packet), &self.takion.crypt_remote) else { return Ok(()) };
        let mut data = packet[h.data_offset..].to_vec();
        crypt.decrypt(key_pos + 16, &mut data);
        if h.is_haptics {
            self.haptic_frames += 1;
            if let Some(haptics) = &mut self.haptics {
                haptics.push(&h, &data);
            }
            return Ok(());
        }
        if !h.is_video {
            if let Some(audio) = &mut self.audio {
                audio.push(&h, &data);
            }
            return Ok(());
        }
        for done in self.video.push(&h, data) {
            match done {
                Assembled::Frame(mut frame) => {
                    self.frames += 1;
                    self.video_bytes += frame.len() as u64;
                    // The decoder needs the stream's SPS/PPS before its first frame.
                    if self.header_sent_for != Some(h.adaptive_stream_index) {
                        if let Some(header) = self.video_headers.get(h.adaptive_stream_index as usize) {
                            frame.splice(0..0, header.iter().copied());
                        }
                        self.header_sent_for = Some(h.adaptive_stream_index);
                    }
                    if let Some(out) = &self.video_out {
                        let _ = out.send(frame);
                    }
                }
                Assembled::Lost { start, end } => {
                    self.frames_lost += end.wrapping_sub(start) as u64 + 1;
                    // Like chiaki: report the corrupt range; and ask for a fresh
                    // keyframe (at most once a second) so the picture recovers.
                    let mut range = Vec::new();
                    field_varint(&mut range, 1, start as u64);
                    field_varint(&mut range, 2, end as u64);
                    self.takion.send_data(true, 1, 2, &message(MSG_CORRUPTFRAME, Some((6, &range))))?;
                    self.request_keyframe()?;
                }
            }
        }
        Ok(())
    }

    /// Asks the PS5 for a fresh keyframe (IDR), at most once a second.
    pub fn request_keyframe(&mut self) -> Result<(), Box<dyn Error>> {
        if self.last_idr_request.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            self.takion.send_data(true, 1, 2, &message(MSG_IDRREQUEST, None))?;
            self.last_idr_request = Some(Instant::now());
        }
        Ok(())
    }

    /// (AV packets missing on arrival, longest time away from the socket since
    /// the last call). Resets the second.
    pub fn net_stats(&mut self) -> (u64, Duration) {
        let away = std::mem::take(&mut self.takion.longest_away);
        (self.takion.missing_av_packets, away)
    }

    /// Video frames that FEC rebuilt instead of dropping.
    pub fn frames_recovered(&self) -> u64 {
        self.video.recovered
    }

    pub fn heartbeat(&mut self) -> Result<(), Box<dyn Error>> {
        Ok(self.takion.send_data(true, 1, 1, &message(MSG_HEARTBEAT, None))?)
    }

    pub fn disconnect(&mut self) -> Result<(), Box<dyn Error>> {
        let mut payload = Vec::new();
        field_bytes(&mut payload, 1, b"Client Disconnecting");
        Ok(self.takion.send_data(true, 1, 1, &message(MSG_DISCONNECT, Some((10, &payload))))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_controller_messages() {
        let mut t = vec![0u8; 25];
        (t[1], t[2]) = (0x21, 0x26);
        t[5..15].fill(1);
        t[15..25].fill(2);
        assert_eq!(
            controller_message(11, &t),
            Some(dualsense::Output::Triggers { left: (0x21, [1; 10]), right: (0x26, [2; 10]) })
        );
        assert_eq!(controller_message(7, &[0, 50, 60]), Some(dualsense::Output::Rumble { left: 50, right: 60 }));
        assert_eq!(controller_message(11, &t[..10]), None);

        let mut pad_info = [0u8; 25];
        pad_info[8..12].copy_from_slice(&[1, 255, 64, 0]);
        let lights = Some(dualsense::Output::Lights { rgb: [255, 64, 0], player: Some(1) });
        assert_eq!(controller_message(9, &pad_info), lights);
        assert_eq!(controller_message(9, &pad_info[8..25]), lights, "the 17-byte form");
        assert_eq!(controller_message(9, &pad_info[..20]), None);
    }

    #[test]
    fn congestion_report_caps_loss_at_five_percent() {
        assert_eq!(congestion_report(400, 0), (400, 0));
        assert_eq!(congestion_report(390, 10), (390, 10)); // 2.5%: reported as is
        assert_eq!(congestion_report(300, 100), (380, 20)); // 25%: capped to 5% of 400
        assert_eq!(congestion_report(0, 0), (0, 0));
    }
}

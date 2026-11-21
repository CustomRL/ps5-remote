//! Starting Remote Play on a paired PS5, ported from chiaki-ng lib/src/session.c
//! and ctrl.c: an HTTP session request that returns a nonce, then the "ctrl" TCP
//! connection, which carries encrypted control messages for the whole session.

use crate::credentials::Credentials;
use crate::http;
use crate::rpcrypt::RpCrypt;
use crate::video::Codec;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use std::error::Error;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::Duration;

const PORT: u16 = 9295;
const TIMEOUT: Duration = Duration::from_secs(5);

pub const MSG_SESSION_ID: u16 = 0x33;
pub const MSG_HEARTBEAT_REQ: u16 = 0xfe;
const MSG_HEARTBEAT_REP: u16 = 0x1fe;
const MSG_MIC_TOGGLE: u16 = 0x36;
const MSG_ENABLE_DUALSENSE: u16 = 0x13;
/// chiaki sends this one by number, without a name.
const MSG_DUALSENSE_CONNECT: u16 = 0x11;
const MSG_DISPLAY_DEVICES: u16 = 0x910;

fn connect(ps5: IpAddr) -> Result<TcpStream, Box<dyn Error>> {
    let tcp = TcpStream::connect_timeout(&SocketAddr::new(ps5, PORT), TIMEOUT)?;
    tcp.set_read_timeout(Some(TIMEOUT))?;
    tcp.set_write_timeout(Some(TIMEOUT))?;
    Ok(tcp)
}

fn reason_hint(reason: &str) -> &'static str {
    match reason.to_ascii_lowercase().trim_start_matches("0x") {
        "80108b10" => {
            " (Remote Play is already in use: by Sony's app, or by an earlier session the PS5 hasn't closed yet. Wait a minute and retry.)"
        }
        "80108b15" => " (Remote Play crashed on the PS5)",
        "80108b11" => " (RP-Version mismatch)",
        _ => "",
    }
}

/// GET /sie/ps5/rp/sess/init with the regist key. The PS5 answers with a 16-byte nonce.
pub fn request_session(ps5: IpAddr, creds: &Credentials) -> Result<[u8; 16], Box<dyn Error>> {
    // chiaki hex-encodes the key only up to its first zero byte.
    let len = creds.regist_key.iter().position(|&b| b == 0).unwrap_or(16);
    let key_hex: String = creds.regist_key[..len].iter().map(|b| format!("{b:02x}")).collect();
    let mut tcp = connect(ps5)?;
    let request = format!(
        "GET /sie/ps5/rp/sess/init HTTP/1.1\r\nHost: {ps5}:{PORT}\r\nUser-Agent: remoteplay Windows\r\n\
         Connection: close\r\nContent-Length: 0\r\nRP-Registkey: {key_hex}\r\nRp-Version: 1.0\r\n\r\n"
    );
    tcp.write_all(request.as_bytes())?; // one write, like chiaki: see Ctrl::open
    let ((code, headers), _) = http::read_head(&mut tcp)?;
    let reason = headers.get("RP-Application-Reason").map_or("none", String::as_str);
    match headers.get("RP-Nonce") {
        Some(nonce) if code == 200 => {
            B64.decode(nonce)?.try_into().map_err(|_| "PS5 sent a nonce of the wrong size".into())
        }
        _ => Err(format!("PS5 refused the session: HTTP {code}, reason {reason}{}", reason_hint(reason)).into()),
    }
}

/// The ctrl connection. Each message is an 8-byte header (u32 BE payload size,
/// u16 BE type, 2 zero bytes) plus a payload encrypted with a per-direction counter.
pub struct Ctrl {
    tcp: TcpStream,
    crypt: RpCrypt,
    counter_local: u64,
    counter_remote: u64,
    buf: Vec<u8>,
    /// First byte of the decrypted RP-Server-Type: 0 = PS4, 1 = PS4 Pro, 2 = PS5.
    pub server_type: Option<u8>,
}

impl Ctrl {
    pub fn open(ps5: IpAddr, creds: &Credentials, nonce: &[u8; 16], codec: Codec) -> Result<Self, Box<dyn Error>> {
        let mut ctrl = Ctrl {
            tcp: connect(ps5)?,
            crypt: RpCrypt::for_auth(nonce, &creds.morning),
            counter_local: 0,
            counter_remote: 0,
            buf: Vec::new(),
            server_type: None,
        };
        // Device ID layout is chiaki's: fixed prefix, 16 random bytes, 6 zero bytes.
        let mut did = [0u8; 32];
        did[..10].copy_from_slice(&[0x00, 0x18, 0x00, 0x00, 0x00, 0x07, 0x00, 0x40, 0x00, 0x80]);
        getrandom::fill(&mut did[10..26])?;

        // The order matters: each field uses the next counter value.
        let auth = ctrl.encrypt_b64(&creds.regist_key);
        let did = ctrl.encrypt_b64(&did);
        let os_type = ctrl.encrypt_b64(b"Win10.0.0\0");
        let bitrate = ctrl.encrypt_b64(&[0; 4]);
        let streaming_type = ctrl.encrypt_b64(&codec.streaming_type().to_le_bytes());
        let request = format!(
            "GET /sie/ps5/rp/sess/ctrl HTTP/1.1\r\nHost: {ps5}:{PORT}\r\nUser-Agent: remoteplay Windows\r\n\
             Connection: keep-alive\r\nContent-Length: 0\r\nRP-Auth: {auth}\r\nRP-Version: 1.0\r\n\
             RP-Did: {did}\r\nRP-ControllerType: 3\r\nRP-ClientType: 11\r\nRP-OSType: {os_type}\r\n\
             RP-ConPath: 1\r\nRP-PadProcNo: 3\r\nRP-StartBitrate: {bitrate}\r\n\
             RP-StreamingType: {streaming_type}\r\n\r\n"
        );
        // A single write, as chiaki does. write!() straight to the socket sends
        // each piece separately, so the request can arrive in fragments.
        ctrl.tcp.write_all(request.as_bytes())?;

        let ((code, headers), rest) = http::read_head(&mut ctrl.tcp).map_err(|e| {
            format!("PS5 dropped the control connection ({e}). If an earlier session just ended, wait a minute and retry.")
        })?;
        if code != 200 {
            return Err(format!("PS5 refused the control connection: HTTP {code}").into());
        }
        // chiaki only spends a remote counter value when this decodes to exactly 16 bytes.
        if let Some(mut st) = headers.get("RP-Server-Type").and_then(|v| B64.decode(v).ok()).filter(|v| v.len() == 16) {
            ctrl.crypt.decrypt(ctrl.counter_remote, &mut st);
            ctrl.counter_remote += 1;
            ctrl.server_type = Some(st[0]);
        }
        ctrl.buf = rest;
        Ok(ctrl)
    }

    fn encrypt_b64(&mut self, data: &[u8]) -> String {
        let mut enc = data.to_vec();
        self.crypt.encrypt(self.counter_local, &mut enc);
        self.counter_local += 1;
        B64.encode(enc)
    }

    pub fn send(&mut self, msg_type: u16, payload: &[u8]) -> Result<(), Box<dyn Error>> {
        let mut msg = Vec::with_capacity(8 + payload.len());
        msg.extend((payload.len() as u32).to_be_bytes());
        msg.extend(msg_type.to_be_bytes());
        msg.extend([0, 0]);
        let mut enc = payload.to_vec();
        if !enc.is_empty() {
            self.crypt.encrypt(self.counter_local, &mut enc);
            self.counter_local += 1;
        }
        msg.extend(enc);
        Ok(self.tcp.write_all(&msg)?)
    }

    /// Next message as (type, decrypted payload). Returns Ok(None) if nothing
    /// arrived within the read timeout.
    pub fn recv(&mut self) -> Result<Option<(u16, Vec<u8>)>, Box<dyn Error>> {
        loop {
            if self.buf.len() >= 8 {
                let size = u32::from_be_bytes(self.buf[..4].try_into().unwrap()) as usize;
                if size > 0x10000 {
                    return Err("PS5 sent an oversized control message".into());
                }
                if self.buf.len() >= 8 + size {
                    let msg_type = u16::from_be_bytes([self.buf[4], self.buf[5]]);
                    let mut payload: Vec<u8> = self.buf.drain(..8 + size).skip(8).collect();
                    if !payload.is_empty() {
                        self.crypt.decrypt(self.counter_remote, &mut payload);
                        self.counter_remote += 1;
                    }
                    return Ok(Some((msg_type, payload)));
                }
            }
            let mut chunk = [0u8; 4096];
            match self.tcp.read(&mut chunk) {
                Ok(0) => return Err("PS5 closed the control connection".into()),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Replies a message needs. Returns the session ID once the PS5 sends it.
    pub fn handle(&mut self, msg_type: u16, payload: &[u8]) -> Result<Option<String>, Box<dyn Error>> {
        match msg_type {
            MSG_HEARTBEAT_REQ => self.send(MSG_HEARTBEAT_REP, &[])?,
            MSG_SESSION_ID => {
                // chiaki's ctrl_enable_features() with DualSense on and the keyboard off.
                self.send(MSG_ENABLE_DUALSENSE, &[0x00, 0x40, 0x00])?;
                self.send(
                    MSG_DUALSENSE_CONNECT,
                    &[0xa0, 0xab, 0x51, 0xbd, 0xd1, 0x7e, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00],
                )?;
                self.send(MSG_MIC_TOGGLE, &[0, 1, 1, 89])?;
                self.send(MSG_MIC_TOGGLE, &[0, 1, 1, 89])?;
                self.send(MSG_DISPLAY_DEVICES, &[0; 4])?;
                // First byte is a length prefix; the rest is an alphanumeric ID.
                let id = payload.get(1..).unwrap_or_default();
                if id.len() >= 24 && id.iter().all(u8::is_ascii_alphanumeric) {
                    return Ok(Some(String::from_utf8_lossy(id).into_owned()));
                }
                return Err("PS5 sent an invalid session ID".into());
            }
            _ => {}
        }
        Ok(None)
    }
}

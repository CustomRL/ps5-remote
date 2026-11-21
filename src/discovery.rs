//! Finds PS5 consoles on the LAN: broadcast one SRCH datagram to UDP 9302 and
//! collect the HTTP-style replies. Port, version string and status codes come
//! from chiaki-ng's lib/src/discovery.c.

use crate::http;
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

const PS5_PORT: u16 = 9302;
const PROTOCOL_VERSION: &str = "00030010";

#[derive(Debug, PartialEq)]
pub enum State {
    Ready,
    Standby,
    Unknown(u16),
}

#[derive(Debug)]
pub struct Host {
    pub addr: SocketAddr,
    pub state: State,
    pub headers: HashMap<String, String>,
}

impl Host {
    pub fn header(&self, key: &str) -> &str {
        self.headers.get(key).map_or("?", String::as_str)
    }
}

/// Parses a reply like "HTTP/1.1 200 Ok\nhost-name:PS5-000\n...".
/// 200 means awake, 620 means rest mode.
pub fn parse_response(text: &str) -> Option<(State, HashMap<String, String>)> {
    let (code, headers) = http::parse_response(text)?;
    let state = match code {
        200 => State::Ready,
        620 => State::Standby,
        c => State::Unknown(c),
    };
    Some((state, headers))
}

pub fn search(timeout: Duration) -> io::Result<Vec<Host>> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    sock.set_broadcast(true)?;
    let msg = format!("SRCH * HTTP/1.1\ndevice-discovery-protocol-version:{PROTOCOL_VERSION}\n");
    sock.send_to(msg.as_bytes(), (Ipv4Addr::BROADCAST, PS5_PORT))?;

    let deadline = Instant::now() + timeout;
    let mut hosts: Vec<Host> = Vec::new();
    let mut buf = [0u8; 2048];
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        // A zero read timeout is rejected by std, so clamp to 1 ms.
        sock.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
        match sock.recv_from(&mut buf) {
            Ok((n, addr)) => {
                let Some((state, headers)) = parse_response(&String::from_utf8_lossy(&buf[..n])) else {
                    continue;
                };
                if !hosts.iter().any(|h| h.addr == addr) {
                    hosts.push(Host { addr, state, headers });
                }
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(hosts)
}

/// Asks a PS5 in rest mode to turn on. chiaki sends this from a local port in
/// 9303..=9319 when it can, so we do too.
pub fn wake(ps5: IpAddr, credential: u64) -> io::Result<()> {
    let local = (9303..=9319).find_map(|port| UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).ok());
    let sock = match local {
        Some(s) => s,
        None => UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?,
    };
    let msg = format!(
        "WAKEUP * HTTP/1.1\nclient-type:vr\nauth-type:R\nmodel:w\napp-type:r\nuser-credential:{credential}\n\
         device-discovery-protocol-version:{PROTOCOL_VERSION}\n"
    );
    sock.send_to(msg.as_bytes(), (ps5, PS5_PORT)).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_awake_and_standby_replies() {
        let reply = "HTTP/1.1 200 Ok\r\nhost-id:000000000000\r\nhost-type:PS5\r\nhost-name:PS5-000\r\nhost-request-port:997\r\n";
        let (state, h) = parse_response(reply).unwrap();
        assert_eq!(state, State::Ready);
        assert_eq!(h["host-name"], "PS5-000");
        assert_eq!(h["host-request-port"], "997");

        let (state, _) = parse_response("HTTP/1.1 620 Server Standby\nhost-type:PS5\n").unwrap();
        assert_eq!(state, State::Standby);

        assert!(parse_response("garbage").is_none());
    }
}

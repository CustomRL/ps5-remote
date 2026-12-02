//! Pairing ("regist") with a PS5 over the LAN, ported from chiaki-ng
//! lib/src/regist.c. The PS5 must be showing Settings > System > Remote Play >
//! Link Device; the PIN on that screen keys the encryption of the exchange.

use crate::http;
use crate::rpcrypt::RpCrypt;
use std::collections::HashMap;
use std::error::Error;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

const PORT: u16 = 9295;
const TIMEOUT: Duration = Duration::from_secs(5);
// Fixed string chiaki-ng sends for every client.
const CLIENT_TYPE: &str = "dabfa2ec873de5839bee8d3f4c0239c4282c07c25c6077a2931afcf0adc0d34f";

/// Pairs with the PS5 at `ps5` and returns the credentials it hands out.
pub fn pair(ps5: IpAddr, pin: u32, account_id: &str) -> Result<HashMap<String, String>, Box<dyn Error>> {
    let ps5 = announce(ps5, PORT)?;
    std::thread::sleep(Duration::from_millis(100)); // chiaki: the console doesn't accept the request immediately

    let mut ambassador = [0u8; 16];
    getrandom::fill(&mut ambassador)?;
    let (crypt, payload) = request_payload(ambassador, pin, account_id);
    // The odd " HTTP/1.1" line and fake HOST are copied verbatim from chiaki-ng.
    let head = format!(
        "POST /sie/ps5/rp/sess/rgst HTTP/1.1\r\n HTTP/1.1\r\nHOST: 10.0.2.15\r\nUser-Agent: remoteplay Windows\r\n\
         Connection: close\r\nContent-Length: {}\r\nRP-Version: 1.0\r\n\r\n",
        payload.len()
    );

    let mut tcp = TcpStream::connect_timeout(&SocketAddr::new(ps5, PORT), TIMEOUT)?;
    tcp.set_read_timeout(Some(TIMEOUT))?;
    tcp.set_write_timeout(Some(TIMEOUT))?;
    tcp.write_all(head.as_bytes())?;
    tcp.write_all(&payload)?;

    let (code, headers, mut body) = read_response(&mut tcp)?;
    if code != 200 {
        let reason = headers.get("RP-Application-Reason").map_or("none", String::as_str);
        let hint = match reason.to_ascii_lowercase().trim_start_matches("0x") {
            "80108b09" => " (wrong or expired PIN)",
            "80108b02" => " (wrong PSN account ID)",
            _ => "",
        };
        return Err(format!("PS5 rejected pairing: HTTP {code}, reason {reason}{hint}").into());
    }
    crypt.decrypt(0, &mut body);
    let fields = http::parse_headers(&String::from_utf8_lossy(&body));

    for (key, hex_len) in [("PS5-RegistKey", None), ("RP-Key", Some(32)), ("PS5-Mac", Some(12))] {
        let v = fields.get(key).ok_or(format!("PS5 response is missing {key}"))?;
        let bad_len = hex_len.is_some_and(|n| v.len() != n) || v.is_empty() || v.len() > 32 || v.len() % 2 != 0;
        if bad_len || !v.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("PS5 sent an invalid {key}").into());
        }
    }
    Ok(fields)
}

/// UDP "SRC3" -> "RES3" handshake that tells the PS5 a pairing request is coming.
/// Sent to `ps5` and, like chiaki-ng's "find automatically", to the whole network:
/// only a PS5 showing Link Device answers, so this also finds the right one when
/// there are several (or one with two addresses). Returns the address that answered.
fn announce(ps5: IpAddr, port: u16) -> Result<IpAddr, Box<dyn Error>> {
    let sock = UdpSocket::bind(if ps5.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
    sock.send_to(b"SRC3\0", (ps5, port))?;
    if ps5.is_ipv4() {
        sock.set_broadcast(true)?;
        let _ = sock.send_to(b"SRC3\0", (Ipv4Addr::BROADCAST, port)); // best effort
    }
    let deadline = Instant::now() + TIMEOUT;
    let mut buf = [0u8; 256];
    let mut refused = false;
    while let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
        sock.set_read_timeout(Some(left))?;
        match sock.recv_from(&mut buf) {
            Ok((n, from)) if buf[..n].starts_with(b"RES3") => return Ok(from.ip()),
            Ok(_) => {}
            // Windows reports a console's ICMP "port unreachable" as a reset. Another
            // PS5 may still answer, so keep listening.
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => refused = true,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => break,
            Err(e) => return Err(e.into()),
        }
    }
    if refused {
        return Err("The PS5 refused pairing: keep its Link Device screen open with the number showing.".into());
    }
    // The address Windows sends from to reach the PS5: on another network than the
    // PS5's, a VPN or virtual network adapter is diverting the traffic.
    let from = UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect((ps5, port)).and(s.local_addr()));
    let from = from.map_or("unknown".to_string(), |a| a.ip().to_string());
    Err(format!(
        "The PS5 at {ps5} didn't answer the pairing request (this PC sends to it from {from}). Check:\n\
         - its Link Device screen is open with the number showing (it expires after a few minutes);\n\
         - any VPN is off, and security software isn't blocking ps5-remote;\n\
         - the PC and the PS5 are on the same network. College, hotel and guest networks often keep\n  \
         devices from reaching each other; there, connect both to your own router or a phone hotspot."
    )
    .into())
}

/// Builds the request body: 0x1e0 bytes of filler carrying the obfuscated
/// ambassador at fixed offsets, then the encrypted account header.
fn request_payload(ambassador: [u8; 16], pin: u32, account_id: &str) -> (RpCrypt, Vec<u8>) {
    let mut buf = vec![b'A'; 0x1e0]; // filler; chiaki notes it can be random
    let key_0_off = (buf[0x18d] & 0x1f) as usize;
    let key_1_off = (buf[0] >> 3) as usize;
    let crypt = RpCrypt::for_regist(ambassador, key_0_off, pin);
    let aero = crypt.aeropause(key_1_off);
    buf[0xc7..0xcf].copy_from_slice(&aero[8..]);
    buf[0x191..0x199].copy_from_slice(&aero[..8]);

    let mut inner = format!("Client-Type: {CLIENT_TYPE}\r\nNp-AccountId: {account_id}\r\n").into_bytes();
    crypt.encrypt(0, &mut inner);
    buf.extend(inner);
    (crypt, buf)
}

/// Reads an HTTP response and returns (status, headers, body of Content-Length bytes).
fn read_response(tcp: &mut TcpStream) -> Result<(u16, HashMap<String, String>, Vec<u8>), Box<dyn Error>> {
    let ((code, headers), mut body) = http::read_head(tcp)?;
    let len: usize = headers.get("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if len > 8192 {
        return Err("PS5 response body is too large".into());
    }
    let mut chunk = [0u8; 1500];
    while body.len() < len {
        let n = tcp.read(&mut chunk)?;
        if n == 0 {
            return Err("PS5 closed the connection mid-response".into());
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(len);
    Ok((code, headers, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_hides_ambassador_and_encrypts_account() {
        let amb = [7u8; 16];
        let (crypt, payload) = request_payload(amb, 12345678, "AAAAAAAAAAA=");
        let aero = crypt.aeropause(8); // 'A' filler: 0x41 >> 3
        assert_eq!(&payload[0xc7..0xcf], &aero[8..]);
        assert_eq!(&payload[0x191..0x199], &aero[..8]);
        let mut inner = payload[0x1e0..].to_vec();
        crypt.decrypt(0, &mut inner);
        assert!(String::from_utf8(inner).unwrap().ends_with("Np-AccountId: AAAAAAAAAAA=\r\n"));
    }

    // A tester's pairing timed out although discovery had found a PS5. With two PS5s
    // (or one on cable and Wi-Fi) the one showing Link Device can be at another address.
    #[test]
    fn pairs_with_whichever_ps5_answers() {
        let found = UdpSocket::bind("127.0.0.1:0").unwrap(); // stays silent
        found.set_read_timeout(Some(TIMEOUT)).unwrap();
        let port = found.local_addr().unwrap().port();
        let other = UdpSocket::bind("127.0.0.2:0").unwrap();
        let ps5 = std::thread::spawn(move || {
            let mut buf = [0u8; 16];
            let (n, client) = found.recv_from(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"SRC3\0");
            other.send_to(b"RES3", client).unwrap();
        });
        assert_eq!(announce([127, 0, 0, 1].into(), port).unwrap(), IpAddr::from([127, 0, 0, 2]));
        ps5.join().unwrap();
    }

    #[test]
    fn explains_when_no_ps5_answers() {
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap(); // receives, never answers
        let err = announce([127, 0, 0, 1].into(), silent.local_addr().unwrap().port()).unwrap_err().to_string();
        assert!(err.contains("didn't answer") && err.contains("sends to it from 127.0.0.1"), "{err}");
    }
}

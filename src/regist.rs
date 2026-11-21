//! Pairing ("regist") with a PS5 over the LAN, ported from chiaki-ng
//! lib/src/regist.c. The PS5 must be showing Settings > System > Remote Play >
//! Link Device; the PIN on that screen keys the encryption of the exchange.

use crate::http;
use crate::rpcrypt::RpCrypt;
use std::collections::HashMap;
use std::error::Error;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;

const PORT: u16 = 9295;
const TIMEOUT: Duration = Duration::from_secs(5);
// Fixed string chiaki-ng sends for every client.
const CLIENT_TYPE: &str = "dabfa2ec873de5839bee8d3f4c0239c4282c07c25c6077a2931afcf0adc0d34f";
/// Response fields that later phases need. Everything else (e.g. Wi-Fi AP keys) is dropped.
pub const KEPT_FIELDS: [&str; 5] = ["PS5-Nickname", "PS5-Mac", "PS5-RegistKey", "RP-Key", "RP-KeyType"];

/// Pairs with the PS5 at `ps5` and returns the credentials it hands out.
pub fn pair(ps5: IpAddr, pin: u32, account_id: &str) -> Result<HashMap<String, String>, Box<dyn Error>> {
    announce(ps5)?;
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
    Ok(fields.into_iter().filter(|(k, _)| KEPT_FIELDS.contains(&k.as_str())).collect())
}

/// UDP "SRC3" -> "RES3" handshake that tells the PS5 a pairing request is coming.
fn announce(ps5: IpAddr) -> Result<(), Box<dyn Error>> {
    let sock = UdpSocket::bind(if ps5.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
    sock.connect((ps5, PORT))?;
    sock.set_read_timeout(Some(TIMEOUT))?;
    sock.send(b"SRC3\0")?;
    let mut buf = [0u8; 256];
    loop {
        match sock.recv(&mut buf) {
            Ok(n) if buf[..n].starts_with(b"RES3") => return Ok(()),
            Ok(_) => continue,
            // Windows reports the console's ICMP "port unreachable" as a reset.
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {
                return Err("PS5 refused pairing. Keep the Link Device screen with the PIN open.".into());
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                return Err("PS5 did not answer the pairing request. Is the Link Device screen open?".into());
            }
            Err(e) => return Err(e.into()),
        }
    }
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
    let mut data = Vec::new();
    let mut chunk = [0u8; 1500];
    let header_end = loop {
        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        let n = tcp.read(&mut chunk)?;
        if n == 0 || data.len() > 8192 {
            return Err("PS5 closed the connection without a valid response".into());
        }
        data.extend_from_slice(&chunk[..n]);
    };
    let (code, headers) = http::parse_response(&String::from_utf8_lossy(&data[..header_end]))
        .ok_or("PS5 sent an unreadable response")?;
    let len: usize = headers.get("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if len > 8192 {
        return Err("PS5 response body is too large".into());
    }
    while data.len() < header_end + len {
        let n = tcp.read(&mut chunk)?;
        if n == 0 {
            return Err("PS5 closed the connection mid-response".into());
        }
        data.extend_from_slice(&chunk[..n]);
    }
    Ok((code, headers, data[header_end..header_end + len].to_vec()))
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
}

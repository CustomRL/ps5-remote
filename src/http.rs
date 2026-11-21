//! Parsing for the HTTP-style text the PS5 sends: discovery replies, pairing
//! responses, and the encrypted "Key: value" bodies inside them.

use std::collections::HashMap;
use std::error::Error;
use std::io::Read;

pub type Head = (u16, HashMap<String, String>);

/// Reads until the blank line ending an HTTP header. Returns the parsed header
/// and any bytes that arrived after it (a body, or the PS5's first messages).
pub fn read_head(r: &mut impl Read) -> Result<(Head, Vec<u8>), Box<dyn Error>> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 1500];
    let end = loop {
        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        let n = r.read(&mut chunk)?;
        if n == 0 || data.len() > 8192 {
            return Err("PS5 closed the connection without a valid response".into());
        }
        data.extend_from_slice(&chunk[..n]);
    };
    let head = parse_response(&String::from_utf8_lossy(&data[..end])).ok_or("PS5 sent an unreadable response")?;
    Ok((head, data.split_off(end)))
}

/// "HTTP/1.1 200 Ok\r\nKey: value\r\n..." -> (200, headers)
pub fn parse_response(text: &str) -> Option<(u16, HashMap<String, String>)> {
    let (status, rest) = text.split_once('\n').unwrap_or((text, ""));
    let code = status.split_whitespace().nth(1)?.parse().ok()?;
    Some((code, parse_headers(rest)))
}

pub fn parse_headers(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status_and_headers() {
        let (code, h) = parse_response("HTTP/1.1 200 Ok\r\nhost-type:PS5\r\nContent-Length: 12\r\n\r\n").unwrap();
        assert_eq!(code, 200);
        assert_eq!(h["host-type"], "PS5");
        assert_eq!(h["Content-Length"], "12");
        assert_eq!(parse_response("HTTP/1.1 620 Server Standby").unwrap().0, 620);
        assert!(parse_response("garbage").is_none());
    }
}

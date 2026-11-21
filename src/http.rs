//! Parsing for the HTTP-style text the PS5 sends: discovery replies, pairing
//! responses, and the encrypted "Key: value" bodies inside them.

use std::collections::HashMap;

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

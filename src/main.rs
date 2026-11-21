mod credentials;
mod discovery;
mod http;
mod regist;
mod rpcrypt;
mod session;

use std::error::Error;
use std::net::IpAddr;
use std::process::ExitCode;
use std::time::{Duration, Instant};

const USAGE: &str = "usage:
  ps5-remote                          find PS5 consoles on the network
  ps5-remote pair <PIN> <ACCOUNT_ID>  pair with the PS5
      PIN         8 digits from PS5 Settings > System > Remote Play > Link Device
      ACCOUNT_ID  base64 PSN account ID (12 characters, ends in '=')
  ps5-remote connect                  start a session and show control messages for 30 s";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => list(),
        // The PS5 shows the PIN as "1234 5678", so it may arrive as two arguments.
        ["pair", pin @ .., account_id] => match parse_pin(pin) {
            Some(pin) => pair(pin, account_id),
            None => Err("PIN must be the 8 digits shown on the PS5's Link Device screen".into()),
        },
        ["connect"] => connect(),
        _ => Err(USAGE.into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn list() -> Result<(), Box<dyn Error>> {
    let hosts = discovery::search(Duration::from_secs(2))?;
    if hosts.is_empty() {
        return Err("No PS5 answered. Is it on (or in rest mode) and on the same network as this PC?".into());
    }
    for h in &hosts {
        println!(
            "{:?}  {}  ({})  at {}  id={}  firmware={}  running={}",
            h.state,
            h.header("host-name"),
            h.header("host-type"),
            h.addr.ip(),
            h.header("host-id"),
            h.header("system-version"),
            h.header("running-app-name"),
        );
    }
    Ok(())
}

fn parse_pin(parts: &[&str]) -> Option<u32> {
    let pin = parts.concat().replace(' ', "");
    (pin.len() == 8 && pin.bytes().all(|b| b.is_ascii_digit())).then(|| pin.parse().ok())?
}

fn pair(pin: u32, account_id: &str) -> Result<(), Box<dyn Error>> {
    let is_b64 = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
    if account_id.len() != 12 || !account_id.ends_with('=') || !account_id.bytes().take(11).all(is_b64) {
        return Err("ACCOUNT_ID must be the 12-character base64 ID ending in '='".into());
    }
    let fields = regist::pair(find_ps5()?, pin, account_id)?;
    let path = credentials::save(&fields)?;
    println!(
        "Paired with {}. Credentials saved to {}",
        fields.get("PS5-Nickname").map_or("the PS5", String::as_str),
        path.display()
    );
    Ok(())
}

/// Address of the first awake PS5 on the network.
fn find_ps5() -> Result<IpAddr, Box<dyn Error>> {
    let ps5 = discovery::search(Duration::from_secs(2))?
        .into_iter()
        .find(|h| h.header("host-type") == "PS5")
        .ok_or("No PS5 found on the network")?;
    if ps5.state != discovery::State::Ready {
        return Err("The PS5 is in rest mode. Turn it on first (waking it is not built yet).".into());
    }
    Ok(ps5.addr.ip())
}

fn connect() -> Result<(), Box<dyn Error>> {
    let creds = credentials::load()?;
    let ps5 = find_ps5()?;
    let nonce = session::request_session(ps5, &creds)?;
    println!("Step 1 OK: the PS5 accepted the session request.");

    let mut ctrl = session::Ctrl::open(ps5, &creds, &nonce)?;
    let server = match ctrl.server_type {
        Some(2) => "PS5".to_string(),
        Some(t) => format!("unexpected type {t}, so decryption is probably wrong"),
        None => "not reported".to_string(),
    };
    println!("Step 2 OK: control connection open. Server type: {server}.");

    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(30) {
        let Some((msg_type, payload)) = ctrl.recv()? else { continue };
        let name = match msg_type {
            session::MSG_SESSION_ID => "session ID",
            session::MSG_HEARTBEAT_REQ => "heartbeat",
            _ => "other",
        };
        println!("  {:>5.1}s  message 0x{msg_type:x} ({name}), {} bytes", start.elapsed().as_secs_f32(), payload.len());
        if ctrl.handle(msg_type, &payload)?.is_some() {
            println!("          got a valid session ID");
        }
    }
    println!("Done after 30 s. The PS5 kept the control connection open.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_accepts_the_ps5_display_format() {
        assert_eq!(parse_pin(&["1234", "5678"]), Some(12345678));
        assert_eq!(parse_pin(&["1234 5678"]), Some(12345678));
        assert_eq!(parse_pin(&["01234567"]), Some(1234567));
        assert_eq!(parse_pin(&["1234"]), None);
        assert_eq!(parse_pin(&["1234567a"]), None);
        assert_eq!(parse_pin(&[]), None);
    }
}

mod audio;
mod credentials;
mod discovery;
mod dualsense;
mod ecdh;
mod feedback;
mod fec;
mod gkcrypt;
mod haptics;
mod http;
mod mfdecode;
mod overlay;
mod play;
mod protobuf;
mod psn;
mod regist;
mod render;
mod rpcrypt;
mod session;
mod setup;
mod stream;
mod takion;
mod video;
mod window;

use std::error::Error;
use std::net::IpAddr;
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "usage:
  ps5-remote                          find PS5 consoles on the network
  ps5-remote pair <PIN> <ACCOUNT_ID>  pair with the PS5
      PIN         8 digits from PS5 Settings > System > Remote Play > Link Device
      ACCOUNT_ID  base64 PSN account ID (12 characters, ends in '=')
  ps5-remote connect [SECONDS]        play: video window plus DualSense input, until the window
                                      closes, Ctrl+C, or SECONDS (at most 600) if given
  ps5-remote psn-login                sign in to PSN for game icons, with the NPSSO on the clipboard
                                      (from https://ca.account.sony.com/api/v1/ssocookie)
  ps5-remote setup                    guided first-run setup: PSN sign-in, then pairing (PIN only)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => list(),
        // The PS5 shows the PIN as "1234 5678", so it may arrive as two arguments.
        ["pair", pin @ .., account_id] => match parse_pin(pin) {
            Some(pin) => pair(pin, account_id),
            None => Err("PIN must be the 8 digits shown on the PS5's Link Device screen".into()),
        },
        ["psn-login"] => psn::login(),
        ["setup"] => setup::run(),
        ["connect"] => awake_ps5().and_then(|ps5| play::run(ps5, u64::MAX)),
        ["connect", secs] => match secs.parse() {
            Ok(secs) if secs <= 600 => awake_ps5().and_then(|ps5| play::run(ps5, secs)),
            _ => Err("connect takes a number of seconds, at most 600".into()),
        },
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

/// The first PS5 on the network, or the one whose host-id is `mac` (from pairing):
/// shared networks such as college ones can have several.
fn search_ps5(mac: Option<&str>) -> Result<discovery::Host, Box<dyn Error>> {
    let mut ps5s = discovery::search(Duration::from_secs(2))?.into_iter().filter(|h| h.header("host-type") == "PS5").peekable();
    if ps5s.peek().is_none() {
        return Err("No PS5 found on the network. In rest mode it only answers if Settings > System > \
                    Power Saving > Features Available in Rest Mode > Stay Connected to the Internet is on."
            .into());
    }
    Ok(ps5s.find(|h| mac.is_none_or(|m| h.header("host-id").eq_ignore_ascii_case(m))).ok_or(
        "Other PS5s answered, but not the one this PC is paired with. Is it on, and on this network?",
    )?)
}

/// Address of the first awake PS5 on the network.
fn find_ps5() -> Result<IpAddr, Box<dyn Error>> {
    let ps5 = search_ps5(None)?;
    if ps5.state != discovery::State::Ready {
        return Err("The PS5 is in rest mode. Turn it on first.".into());
    }
    Ok(ps5.addr.ip())
}

/// Like find_ps5, but wakes a PS5 in rest mode and waits up to a minute for it.
fn awake_ps5() -> Result<IpAddr, Box<dyn Error>> {
    let creds = credentials::load()?;
    let ps5 = search_ps5(creds.mac.as_deref())?;
    if ps5.state == discovery::State::Ready {
        return Ok(ps5.addr.ip());
    }
    let credential = creds.wake_credential().ok_or("The saved regist key can't be used to wake the PS5.")?;
    println!("The PS5 is in rest mode. Waking it...");
    let start = std::time::Instant::now();
    let mut last_wake = None::<std::time::Instant>;
    while start.elapsed() < Duration::from_secs(60) {
        // Resend now and then in case a packet got lost.
        if last_wake.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)) {
            discovery::wake(ps5.addr.ip(), credential)?;
            last_wake = Some(std::time::Instant::now());
        }
        if let Ok(host) = search_ps5(creds.mac.as_deref()) {
            if host.state == discovery::State::Ready {
                println!("Awake after {:.0} s.", start.elapsed().as_secs_f32());
                return Ok(host.addr.ip());
            }
        }
    }
    Err("The PS5 did not wake up within 60 s.".into())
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

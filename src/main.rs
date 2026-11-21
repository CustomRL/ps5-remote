mod credentials;
mod discovery;
mod dualsense;
mod ecdh;
mod feedback;
mod gkcrypt;
mod http;
mod protobuf;
mod regist;
mod rpcrypt;
mod session;
mod stream;
mod takion;

use std::error::Error;
use std::net::IpAddr;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const USAGE: &str = "usage:
  ps5-remote                          find PS5 consoles on the network
  ps5-remote pair <PIN> <ACCOUNT_ID>  pair with the PS5
      PIN         8 digits from PS5 Settings > System > Remote Play > Link Device
      ACCOUNT_ID  base64 PSN account ID (12 characters, ends in '=')
  ps5-remote connect [SECONDS]        play: send DualSense input to the PS5 until Ctrl+C
                                      or SECONDS (default and maximum 600)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => list(),
        // The PS5 shows the PIN as "1234 5678", so it may arrive as two arguments.
        ["pair", pin @ .., account_id] => match parse_pin(pin) {
            Some(pin) => pair(pin, account_id),
            None => Err("PIN must be the 8 digits shown on the PS5's Link Device screen".into()),
        },
        ["connect"] => connect(600),
        ["connect", secs] => match secs.parse() {
            Ok(secs) if secs <= 600 => connect(secs),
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

fn connect(max_secs: u64) -> Result<(), Box<dyn Error>> {
    let creds = credentials::load()?;
    let ps5 = find_ps5()?;
    let nonce = session::request_session(ps5, &creds)?;
    println!("Step 1 OK: the PS5 accepted the session request.");
    // chiaki pauses here too ("PS4 doesn't always react right away"). Connecting
    // at once got the ctrl connection reset in 3 of 3 runs; with this, 3 of 3 worked.
    std::thread::sleep(Duration::from_millis(100));

    let mut ctrl = session::Ctrl::open(ps5, &creds, &nonce)?;
    let server = match ctrl.server_type {
        Some(2) => "PS5".to_string(),
        Some(t) => format!("unexpected type {t}, so decryption is probably wrong"),
        None => "not reported".to_string(),
    };
    println!("Step 2 OK: control connection open. Server type: {server}.");

    // The stream needs the session ID, which the PS5 sends on ctrl first.
    let start = Instant::now();
    let session_id = loop {
        if start.elapsed() > Duration::from_secs(10) {
            return Err("PS5 sent no session ID within 10 s".into());
        }
        if let Some((msg_type, payload)) = ctrl.recv()? {
            if let Some(id) = ctrl.handle(msg_type, &payload)? {
                break id;
            }
        }
    };
    // From here ctrl only needs heartbeat replies, so it gets its own thread.
    std::thread::spawn(move || loop {
        let result = ctrl.recv().and_then(|m| m.map_or(Ok(None), |(t, p)| ctrl.handle(t, &p)));
        if let Err(e) = result {
            eprintln!("control connection: {e}");
            return;
        }
    });

    let mut stream = stream::Stream::start(ps5, &rpcrypt::RpCrypt::for_auth(&nonce, &creds.morning), &session_id)?;
    println!("Step 3 OK: stream connected (Takion handshake, key exchange, stream info).");

    let pad = controller_thread()?;
    println!("Step 4: DualSense found. Its input now goes to the PS5. Press Ctrl+C to end the session.");
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::Relaxed))?;

    let start = Instant::now();
    let (mut last_heartbeat, mut last_report) = (Instant::now(), Instant::now());
    let mut buttons = 0;
    let result = loop {
        if stop.load(Ordering::Relaxed) {
            break Ok(());
        }
        // Time limit, also so a forgotten session doesn't run forever.
        if start.elapsed() > Duration::from_secs(max_secs) {
            println!("Reached the {max_secs} s limit.");
            break Ok(());
        }
        match pad.try_recv() {
            Ok(state) => {
                let pressed = state.buttons & !buttons;
                buttons = state.buttons;
                for (bit, name) in feedback::NAMES.iter().enumerate() {
                    if pressed >> bit & 1 == 1 {
                        println!("  pressed {name}");
                    }
                }
                stream.set_controller(state)?;
                continue;
            }
            Err(mpsc::TryRecvError::Disconnected) => break Err("lost the DualSense".into()),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if last_heartbeat.elapsed() >= Duration::from_secs(1) {
            stream.heartbeat()?;
            last_heartbeat = Instant::now();
        }
        // Short wait so controller input goes out within a couple of milliseconds.
        if let Some((msg_type, raw)) = stream.next_message(Duration::from_millis(2))? {
            if msg_type == stream::MSG_DISCONNECT {
                return Err(format!("PS5 ended the stream: {}", stream::disconnect_reason(&raw)).into());
            }
        }
        if last_report.elapsed() >= Duration::from_secs(10) {
            println!(
                "  {:>4.0}s  {} video/audio packets so far, {} failed the MAC check",
                start.elapsed().as_secs_f32(),
                stream.av_packets,
                stream.bad_macs
            );
            last_report = Instant::now();
        }
    };
    stream.disconnect()?;
    println!("Sent DISCONNECT after {:.0} s.", start.elapsed().as_secs_f32());
    result
}

/// Reads the DualSense on its own thread and passes on each changed state.
fn controller_thread() -> Result<mpsc::Receiver<feedback::ControllerState>, Box<dyn Error>> {
    let device = dualsense::open()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 64];
        let mut last = None;
        loop {
            let n = match device.read_timeout(&mut buf, 1000) {
                Ok(n) => n,
                Err(e) => return eprintln!("DualSense read failed: {e}"),
            };
            let Some(state) = dualsense::parse(&buf[..n]) else { continue };
            if last != Some(state) {
                last = Some(state);
                if tx.send(state).is_err() {
                    return;
                }
            }
        }
    });
    Ok(rx)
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

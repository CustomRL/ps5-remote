mod discovery;

use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    let hosts = match discovery::search(Duration::from_secs(2)) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("discovery failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    if hosts.is_empty() {
        eprintln!("No PS5 answered. Is it on (or in rest mode) and on the same network as this PC?");
        return ExitCode::FAILURE;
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
    ExitCode::SUCCESS
}

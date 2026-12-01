//! The desktop launcher: runs `ps5-remote connect` with no console window and
//! shows any error in a message box. A console program started from a shortcut
//! gets a console window, and closing that would kill the session without the
//! DISCONNECT the PS5 needs (it then refuses sessions for about a minute).
//! On a PC that isn't paired yet it first runs `ps5-remote setup`, in a console.
#![windows_subsystem = "windows"]

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
use windows::core::{HSTRING, w};

/// The program gets a console that is never shown.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// The program gets a console window of its own.
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

fn main() {
    let message = match run() {
        Ok(()) => return,
        Err(message) => message,
    };
    // SAFETY: a modal message box with valid strings and no owner window.
    unsafe { MessageBoxW(None, &HSTRING::from(message), w!("PS5 Remote"), MB_ICONERROR) };
}

/// Ok also when setup was left unfinished: setup has shown its own message.
fn run() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("ps5-remote.exe");
    let start_failed = |e: std::io::Error| format!("Couldn't start ps5-remote.exe: {e}");
    if !paired() {
        let setup = Command::new(&exe).arg("setup").creation_flags(CREATE_NEW_CONSOLE).status().map_err(start_failed)?;
        if !setup.success() {
            return Ok(());
        }
    }
    let out = Command::new(&exe)
        .arg("connect")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(start_failed)?;
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
}

/// Whether this PC has paired with a PS5: the file credentials.rs keeps.
fn paired() -> bool {
    std::env::var_os("APPDATA").is_some_and(|d| Path::new(&d).join("ps5-remote").join("ps5.txt").exists())
}

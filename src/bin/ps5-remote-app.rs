//! The desktop launcher: runs `ps5-remote connect` with no console window and
//! shows any error in a message box. A console program started from a shortcut
//! gets a console window, and closing that would kill the session without the
//! DISCONNECT the PS5 needs (it then refuses sessions for about a minute).
#![windows_subsystem = "windows"]

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
use windows::core::{HSTRING, w};

/// The program gets a console that is never shown.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn main() {
    let run = std::env::current_exe().and_then(|exe| {
        Command::new(exe.with_file_name("ps5-remote.exe"))
            .arg("connect")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    });
    let message = match run {
        Ok(out) if out.status.success() => return,
        Ok(out) => String::from_utf8_lossy(&out.stderr).trim().to_string(),
        Err(e) => format!("Couldn't start ps5-remote.exe: {e}"),
    };
    // SAFETY: a modal message box with valid strings and no owner window.
    unsafe { MessageBoxW(None, &HSTRING::from(message), w!("PS5 Remote"), MB_ICONERROR) };
}

//! The video window: a plain Win32 window. Its message loop runs on the main
//! thread; the GPU draws into it from the video thread (see render.rs).

use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, IDC_ARROW,
    LoadCursorW, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SetWindowTextW, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE,
    WM_ERASEBKGND, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{HSTRING, Result, w};

/// Set when the user closes the window (there is only ever one).
static CLOSED: AtomicBool = AtomicBool::new(false);

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // The session ends cleanly first; the window goes when Window is dropped.
        WM_CLOSE => {
            CLOSED.store(true, Ordering::Relaxed);
            LRESULT(0)
        }
        // The GPU paints every pixel; skipping the erase avoids flicker.
        WM_ERASEBKGND => LRESULT(1),
        // SAFETY: the default handler, called with the message we were given.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub struct Window {
    hwnd: HWND,
}

impl Window {
    /// Opens a window whose drawing area is `width` x `height` real pixels.
    pub fn open(title: &str, width: i32, height: i32) -> Result<Self> {
        // SAFETY: plain Win32 calls with valid arguments, on the thread that will
        // pump this window's messages.
        unsafe {
            // Without this, at display scaling above 100% Windows stretches the
            // window and blurs it (the dev PC runs at 125%).
            windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
                windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            );
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: w!("ps5-remote"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let mut rect = RECT { left: 0, top: 0, right: width, bottom: height };
            AdjustWindowRect(&mut rect, WS_OVERLAPPEDWINDOW, false)?;
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("ps5-remote"),
                &HSTRING::from(title),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                rect.right - rect.left,
                rect.bottom - rect.top,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            Ok(Window { hwnd })
        }
    }

    /// The handle, as a plain number so it can go to the video thread.
    pub fn handle(&self) -> isize {
        self.hwnd.0 as isize
    }

    pub fn set_title(&self, title: &str) {
        // SAFETY: our own window, on its own thread.
        unsafe {
            let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title));
        }
    }

    /// Handles waiting window messages. False once the user has closed the window.
    pub fn pump(&self) -> bool {
        // SAFETY: the standard message loop on the window's own thread.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        !CLOSED.load(Ordering::Relaxed)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: our own window, destroyed on the thread that created it.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

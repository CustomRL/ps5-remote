//! The video window: a plain Win32 window. Its message loop runs on the main
//! thread; the GPU draws into it from the video thread (see render.rs).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_ESCAPE, VK_F11, VK_RETURN, VK_S, VK_T};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, CS_DBLCLKS, CW_USEDEFAULT, CreateIcon, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyWindow, DispatchMessageW, GWL_STYLE, GetWindowLongW, GetWindowPlacement, HICON, HTCLIENT, HWND_TOP,
    ICON_BIG, ICON_SMALL, IDC_ARROW, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SWP_FRAMECHANGED,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetCursor, SetWindowLongW,
    SetWindowPlacement, SetWindowPos, SetWindowTextW, TranslateMessage, WINDOW_EX_STYLE, WINDOWPLACEMENT, WM_CLOSE,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_SETCURSOR, WM_SETICON, WM_SYSKEYDOWN, WNDCLASSW,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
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
        // Bit 30 set means auto-repeat from holding the key.
        WM_KEYDOWN if VIRTUAL_KEY(wparam.0 as u16) == VK_T => {
            if lparam.0 >> 30 & 1 == 0 {
                let on = !crate::render::TEARING.fetch_xor(true, Ordering::Relaxed);
                println!("Tearing: {} (T switches; in full screen only).", if on { "on" } else { "off" });
            }
            LRESULT(0)
        }
        WM_KEYDOWN if VIRTUAL_KEY(wparam.0 as u16) == VK_S => {
            if lparam.0 >> 30 & 1 == 0 {
                crate::overlay::SHOWN.fetch_xor(true, Ordering::Relaxed);
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let key = VIRTUAL_KEY(wparam.0 as u16);
            let full_screen = WINDOWED.lock().unwrap().is_some();
            if !(key == VK_F11 || msg == WM_SYSKEYDOWN && key == VK_RETURN || key == VK_ESCAPE && full_screen) {
                // SAFETY: the default handler, called with the message we were given.
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            // Bit 30 set means auto-repeat from holding the key.
            if lparam.0 >> 30 & 1 == 0 {
                toggle_full_screen(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            toggle_full_screen(hwnd);
            LRESULT(0)
        }
        // No mouse pointer over the picture in full screen.
        WM_SETCURSOR if lparam.0 as u32 & 0xffff == HTCLIENT && WINDOWED.lock().unwrap().is_some() => {
            // SAFETY: hiding the cursor while it's over our window.
            unsafe { SetCursor(None) };
            LRESULT(1)
        }
        // SAFETY: the default handler, called with the message we were given.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Where the window was before full screen; Some while in full screen.
static WINDOWED: Mutex<Option<WINDOWPLACEMENT>> = Mutex::new(None);

/// Borderless full screen on the window's monitor, or back (Raymond Chen's
/// recipe). A flip-model swap chain covering the monitor presents as directly
/// as exclusive full screen; render.rs follows the size change.
fn toggle_full_screen(hwnd: HWND) {
    // Taken out first: SetWindowPos sends messages that check WINDOWED.
    let windowed = WINDOWED.lock().unwrap().take();
    // SAFETY: plain Win32 calls on our own window, on its own thread.
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        match windowed {
            Some(placement) => {
                SetWindowLongW(hwnd, GWL_STYLE, (style | WS_OVERLAPPEDWINDOW.0) as i32);
                let _ = SetWindowPlacement(hwnd, &placement);
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED;
                let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, flags);
            }
            None => {
                let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let monitor_found = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor);
                if GetWindowPlacement(hwnd, &mut placement).is_err() || !monitor_found.as_bool() {
                    return;
                }
                *WINDOWED.lock().unwrap() = Some(placement);
                SetWindowLongW(hwnd, GWL_STYLE, (style & !WS_OVERLAPPEDWINDOW.0) as i32);
                let r = monitor.rcMonitor;
                let flags = SWP_NOOWNERZORDER | SWP_FRAMECHANGED;
                let _ = SetWindowPos(hwnd, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, flags);
            }
        }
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
                style: CS_DBLCLKS,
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

    /// Shows `icon` (from icon_from_image) in the title bar and taskbar; None
    /// puts back the default. The window owns the icon from then on.
    pub fn set_icon(&self, icon: Option<isize>) {
        let icon = LPARAM(icon.unwrap_or(0));
        // SAFETY: our own window, on its own thread; the old icon is ours and no longer shown.
        unsafe {
            SendMessageW(self.hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(icon));
            let old = SendMessageW(self.hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(icon));
            if old.0 != 0 {
                let _ = DestroyIcon(HICON(old.0 as _));
            }
        }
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

/// A 256x256 window icon from PNG or JPEG bytes, as a plain number so it can
/// cross threads. Decoded and scaled by Windows Imaging Component.
pub fn icon_from_image(image: &[u8]) -> Result<isize> {
    const SIZE: u32 = 256;
    // SAFETY: WIC calls on buffers that outlive them; `bgra` and `mask` are the
    // sizes CreateIcon reads (32-bit colour, 1-bit mask with 2-byte-aligned rows).
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED); // already initialized is fine
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = wic.CreateStream()?;
        stream.InitializeFromMemory(image)?;
        let frame = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?.GetFrame(0)?;
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(&frame, SIZE, SIZE, WICBitmapInterpolationModeFant)?;
        let bgra_source = wic.CreateFormatConverter()?;
        bgra_source.Initialize(
            &scaler,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let mut bgra = vec![0u8; (SIZE * SIZE * 4) as usize];
        bgra_source.CopyPixels(std::ptr::null(), SIZE * 4, &mut bgra)?;
        let mask = vec![0u8; (SIZE * SIZE / 8) as usize];
        let icon = CreateIcon(None, SIZE as i32, SIZE as i32, 1, 32, mask.as_ptr(), bgra.as_ptr())?;
        Ok(icon.0 as isize)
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

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    #[test]
    fn f11_toggles_borderless_full_screen() {
        let window = Window::open("full screen test", 320, 180).unwrap();
        let hwnd = window.hwnd;
        // SAFETY: Win32 calls on the test's own window, on its own thread.
        let rect = || unsafe {
            let mut r = RECT::default();
            GetWindowRect(hwnd, &mut r).unwrap();
            r
        };
        let f11 = || unsafe { SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(VK_F11.0 as usize)), Some(LPARAM(0))) };
        let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: as above.
        assert!(unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor) }.as_bool());

        let windowed = rect();
        f11();
        assert_eq!(rect(), monitor.rcMonitor);
        f11();
        assert_eq!(rect(), windowed);
    }

    #[test]
    fn makes_an_icon_from_a_png() {
        // A 2x2 opaque red PNG.
        let png = [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 2, 8, 6, 0, 0, 0, 114,
            182, 13, 36, 0, 0, 0, 17, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240, 31, 132, 25, 96, 12, 0, 71,
            202, 7, 249, 103, 89, 110, 183, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ];
        assert_ne!(super::icon_from_image(&png).unwrap(), 0);
        assert!(super::icon_from_image(b"not an image").is_err());
    }
}

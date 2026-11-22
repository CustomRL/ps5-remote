//! The video window: a plain Win32 window. Its message loop runs on the main
//! thread; the GPU draws into it from the video thread (see render.rs).

use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, CW_USEDEFAULT, CreateIcon, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow,
    DispatchMessageW, HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, LoadCursorW, MSG, PM_REMOVE, PeekMessageW,
    RegisterClassW, SendMessageW, SetWindowTextW, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE, WM_ERASEBKGND,
    WM_SETICON, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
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

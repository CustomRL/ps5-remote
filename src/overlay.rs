//! The stats line in the window's top-right corner, drawn with Direct2D and
//! DirectWrite straight into the swap chain's back buffer. (An overlay window
//! would make Windows composite the full-screen picture again, adding delay.)

use std::sync::atomic::AtomicBool;
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGISurface, IDXGISwapChain1};
use windows::core::{Result, w};

/// Whether the stats show; S in the window switches it.
pub static SHOWN: AtomicBool = AtomicBool::new(true);

/// Frames shown per second, what the PS5 sends, and the network round trip
/// (`rtt_us` 0: not measured yet).
pub fn stats_text(fps: f64, bits_per_sec: u64, rtt_us: u64, tearing: bool) -> String {
    let ping = if rtt_us == 0 { "-".to_string() } else { format!("{:.1} ms", rtt_us as f64 / 1000.0) };
    let tearing = if tearing { " · tearing" } else { "" };
    format!("{fps:.0} fps · {:.1} Mbps · ping {ping}{tearing}", bits_per_sec as f64 / 1e6)
}

/// What is drawn with, for one back buffer size.
struct Target {
    target: ID2D1RenderTarget,
    text: ID2D1SolidColorBrush,
    shade: ID2D1SolidColorBrush,
    format: IDWriteTextFormat,
    font_size: f32,
    size: (u32, u32),
}

pub struct Overlay {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    /// Holds the back buffer, so it must go before the swap chain resizes.
    target: Option<Target>,
    /// The text last laid out, with its layout and width and height.
    layout: Option<(String, IDWriteTextLayout, f32, f32)>,
}

impl Overlay {
    pub fn new() -> Result<Self> {
        // SAFETY: factory creation; the factories are owned by the Overlay.
        unsafe {
            Ok(Overlay {
                d2d: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
                dwrite: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
                target: None,
                layout: None,
            })
        }
    }

    /// Lets go of the back buffer (before ResizeBuffers).
    pub fn release(&mut self) {
        self.target = None;
    }

    /// Draws `text` into the swap chain's back buffer, which is `size` pixels.
    pub fn draw(&mut self, swap_chain: &IDXGISwapChain1, size: (u32, u32), text: &str) -> Result<()> {
        if !self.target.as_ref().is_some_and(|t| t.size == size) {
            self.target = Some(self.make_target(swap_chain, size)?);
            self.layout = None;
        }
        let t = self.target.as_ref().unwrap();
        // SAFETY: Direct2D/DirectWrite calls on objects we own, on this thread only.
        unsafe {
            if !self.layout.as_ref().is_some_and(|(s, ..)| s == text) {
                let wide: Vec<u16> = text.encode_utf16().collect();
                let layout = self.dwrite.CreateTextLayout(&wide, &t.format, size.0 as f32, size.1 as f32)?;
                let mut m = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut m)?;
                self.layout = Some((text.to_string(), layout, m.width, m.height));
            }
            let (_, layout, width, height) = self.layout.as_ref().unwrap();
            let (pad, margin) = (t.font_size * 0.4, t.font_size * 0.6);
            let right = size.0 as f32 - margin;
            let left = right - width - 2.0 * pad;
            t.target.BeginDraw();
            let shade = D2D_RECT_F { left, top: margin, right, bottom: margin + height + 2.0 * pad };
            t.target.FillRectangle(&shade, &t.shade);
            let origin = windows_numerics::Vector2 { X: left + pad, Y: margin + pad };
            t.target.DrawTextLayout(origin, layout, &t.text, D2D1_DRAW_TEXT_OPTIONS_NONE);
            t.target.EndDraw(None, None)
        }
    }

    fn make_target(&self, swap_chain: &IDXGISwapChain1, size: (u32, u32)) -> Result<Target> {
        // SAFETY: Direct2D/DirectWrite calls; the target keeps its own reference
        // to the back buffer until it's dropped.
        unsafe {
            let surface: IDXGISurface = swap_chain.GetBuffer(0)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                // 96 DPI: Direct2D units are then pixels.
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let target = self.d2d.CreateDxgiSurfaceRenderTarget(&surface, &props)?;
            let color = |r, g, b, a| D2D1_COLOR_F { r, g, b, a };
            // Scaled with the picture: 18 px in a 1080-pixel-high window.
            let font_size = (size.1 as f32 / 60.0).max(12.0);
            let format = self.dwrite.CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_size,
                w!("en-us"),
            )?;
            Ok(Target {
                text: target.CreateSolidColorBrush(&color(1.0, 1.0, 1.0, 1.0), None)?,
                shade: target.CreateSolidColorBrush(&color(0.0, 0.0, 0.0, 0.55), None)?,
                target,
                format,
                font_size,
                size,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_the_stats_line() {
        assert_eq!(stats_text(59.8, 28_440_000, 612, false), "60 fps · 28.4 Mbps · ping 0.6 ms");
        assert_eq!(stats_text(60.0, 0, 0, true), "60 fps · 0.0 Mbps · ping - · tearing");
    }
}

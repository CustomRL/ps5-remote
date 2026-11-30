//! Draws decoded video on the GPU. Direct3D 11's video processor converts NV12
//! to RGB and scales in hardware (on the CPU that took ~4.4 ms per 1080p frame,
//! plus a copy back from the GPU), then a flip-model swap chain presents it
//! (at the next refresh, or at once with TEARING).

use crate::mfdecode::Frame;
use crate::overlay::{self, Overlay};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{E_FAIL, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::{Error, GUID, Interface, Result};

/// Show each frame the moment it's drawn instead of at the next refresh: less
/// delay (up to one refresh), but tear lines unless the monitor has G-Sync or
/// FreeSync. Only takes effect in full screen. T in the window switches it.
pub static TEARING: AtomicBool = AtomicBool::new(false);

/// One Direct3D 11 device for decoding and drawing, so frames never leave the GPU.
pub fn create_device() -> Result<ID3D11Device> {
    // SAFETY: plain D3D11 calls; the device is returned to the caller.
    unsafe {
        let mut device = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device = device.ok_or_else(|| Error::from(E_FAIL))?;
        // Media Foundation uses the device from its own threads.
        let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        // At most one frame queued ahead of the screen, for less delay.
        device.cast::<IDXGIDevice1>()?.SetMaximumFrameLatency(1)?;
        Ok(device)
    }
}

/// Size and offset of a `pw`x`ph` picture fitted into a `w`x`h` area,
/// keeping its aspect ratio.
pub fn fit(pw: u32, ph: u32, w: u32, h: u32) -> (u32, u32, u32, u32) {
    let scale = (w as f64 / pw as f64).min(h as f64 / ph as f64);
    let fw = ((pw as f64 * scale).round() as u32).clamp(1, w);
    let fh = ((ph as f64 * scale).round() as u32).clamp(1, h);
    (fw, fh, (w - fw) / 2, (h - fh) / 2)
}

fn rect(x: u32, y: u32, w: u32, h: u32) -> RECT {
    RECT { left: x as i32, top: y as i32, right: (x + w) as i32, bottom: (y + h) as i32 }
}

fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut r = RECT::default();
    // SAFETY: a valid window handle and a RECT to fill.
    let _ = unsafe { GetClientRect(hwnd, &mut r) };
    (((r.right - r.left).max(1)) as u32, ((r.bottom - r.top).max(1)) as u32)
}

struct Processor {
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    /// (input surface size, output size) it was made for.
    sizes: ((u32, u32), (u32, u32)),
}

pub struct Renderer {
    hwnd: HWND,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext1,
    swap_chain: IDXGISwapChain1,
    /// ALLOW_TEARING when the system supports it, else empty.
    swap_flags: DXGI_SWAP_CHAIN_FLAG,
    size: (u32, u32),
    processor: Option<Processor>,
    /// The back buffer as a video processor target; remade after a resize.
    target: Option<ID3D11VideoProcessorOutputView>,
    overlay: Overlay,
}

impl Renderer {
    pub fn new(device: &ID3D11Device, hwnd: HWND) -> Result<Self> {
        // SAFETY: plain DXGI/D3D11 calls on a live device and window.
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let size = client_size(hwnd);
            let mut tearing = 0i32; // a BOOL
            let can_tear = factory.cast::<IDXGIFactory5>().is_ok_and(|f| {
                f.CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, (&mut tearing as *mut i32).cast(), 4).is_ok()
            }) && tearing != 0;
            let swap_flags = if can_tear { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING } else { DXGI_SWAP_CHAIN_FLAG(0) };
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: size.0,
                Height: size.1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: swap_flags.0 as u32,
                ..Default::default()
            };
            let swap_chain = factory.CreateSwapChainForHwnd(device, hwnd, &desc, None, None)?;
            // Alt+Enter is window.rs's borderless full screen, not DXGI's exclusive mode.
            factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER)?;
            Ok(Renderer {
                hwnd,
                video_device: device.cast()?,
                video_context: device.GetImmediateContext()?.cast()?,
                swap_chain,
                swap_flags,
                size,
                processor: None,
                target: None,
                overlay: Overlay::new()?,
            })
        }
    }

    /// Converts, scales (with black bars) and presents one decoded frame, with
    /// `stats` in the corner unless they are switched off or empty.
    pub fn draw(&mut self, frame: &Frame, stats: &str) -> Result<()> {
        // SAFETY: D3D11 video calls on our device; the input view is released
        // right after the Blt that uses it.
        unsafe {
            let size = client_size(self.hwnd);
            if size != self.size {
                self.target = None; // no references to the old back buffer may remain
                self.overlay.release();
                self.swap_chain.ResizeBuffers(0, size.0, size.1, DXGI_FORMAT_UNKNOWN, self.swap_flags)?;
                self.size = size;
            }
            if !matches!(&self.processor, Some(p) if p.sizes == (frame.coded, size)) {
                self.processor = Some(self.make_processor(frame.coded, size)?);
                self.target = None;
            }
            let p = self.processor.as_ref().unwrap();
            if self.target.is_none() {
                let back: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
                let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
                };
                let mut view = None;
                self.video_device.CreateVideoProcessorOutputView(&back, &p.enumerator, &desc, Some(&mut view))?;
                self.target = view;
            }
            let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: frame.slice },
                },
            };
            let mut input = None;
            self.video_device.CreateVideoProcessorInputView(&frame.texture, &p.enumerator, &desc, Some(&mut input))?;

            let (vw, vh) = frame.visible;
            let (fw, fh, x, y) = fit(vw, vh, size.0, size.1);
            let vc = &self.video_context;
            // The source rect crops the decoder's padding (1088 rows for 1080p).
            vc.VideoProcessorSetStreamSourceRect(&p.processor, 0, true, Some(&rect(0, 0, vw, vh)));
            vc.VideoProcessorSetStreamDestRect(&p.processor, 0, true, Some(&rect(x, y, fw, fh)));
            vc.VideoProcessorSetOutputTargetRect(&p.processor, true, Some(&rect(0, 0, size.0, size.1)));
            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(input),
                ..Default::default()
            }];
            let blt = vc.VideoProcessorBlt(&p.processor, self.target.as_ref(), 0, &streams);
            ManuallyDrop::drop(&mut streams[0].pInputSurface);
            blt?;
            if !stats.is_empty() && overlay::SHOWN.load(Ordering::Relaxed) {
                // The picture matters more than the stats: a failure only turns them off.
                if let Err(e) = self.overlay.draw(&self.swap_chain, size, stats) {
                    overlay::SHOWN.store(false, Ordering::Relaxed);
                    eprintln!("Stats overlay off: {e}");
                }
            }
            // Present at once; with the flip model the newest frame shows at the next
            // refresh, or straight away with tearing.
            let tear = self.swap_flags == DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING && TEARING.load(Ordering::Relaxed);
            self.swap_chain.Present(0, if tear { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) }).ok()
        }
    }

    fn make_processor(&self, input: (u32, u32), output: (u32, u32)) -> Result<Processor> {
        // SAFETY: D3D11 video calls on our device.
        unsafe {
            let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: input.0,
                InputHeight: input.1,
                OutputFrameRate: rate,
                OutputWidth: output.0,
                OutputHeight: output.1,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let enumerator = self.video_device.CreateVideoProcessorEnumerator(&desc)?;
            let processor = self.video_device.CreateVideoProcessor(&enumerator, 0)?;
            let vc = &self.video_context;
            vc.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            // No driver "enhancements" (sharpening, noise reduction): faithful and quicker.
            vc.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            // What the launch spec asks the PS5 for: BT.601, limited range.
            vc.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601);
            vc.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            let black = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } },
            };
            vc.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
            // NVIDIA RTX Video Super Resolution for the upscale (the stream is 1080p at
            // most), if it's on in the NVIDIA app; other GPUs ignore the request. The
            // GUID and settings (version 1, method 2 = super resolution, enable) are
            // NVIDIA's, as Chromium sends them.
            const NVIDIA_PPE: GUID = GUID::from_u128(0xd43ce1b3_1f4b_48ac_baee_c3c25375e6f7);
            let super_resolution: [u32; 3] = [1, 2, 1];
            let _ = vc.VideoProcessorSetStreamExtension(&processor, 0, &NVIDIA_PPE, 12, super_resolution.as_ptr().cast());
            Ok(Processor { enumerator, processor, sizes: (input, output) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_the_picture_with_black_bars() {
        assert_eq!(fit(1920, 1080, 1920, 1080), (1920, 1080, 0, 0));
        assert_eq!(fit(1920, 1080, 1600, 900), (1600, 900, 0, 0));
        assert_eq!(fit(1920, 1080, 1000, 1000), (1000, 563, 0, 218));
        assert_eq!(fit(1920, 1080, 3000, 1080), (1920, 1080, 540, 0));
    }
}

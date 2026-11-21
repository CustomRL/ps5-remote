//! Video decoding with Windows Media Foundation: the built-in H.264 decoder, or
//! the H.265 one from Microsoft's HEVC Video Extensions, in low-latency mode
//! (no frame reordering delay). openh264 needed 10-16 ms per 1080p H.264 frame
//! at ~25 Mbit/s: too close to the 16.7 ms of a 60 fps frame.
//! Output is NV12: a Y plane, then one plane of interleaved U and V.

use crate::video::Codec;
use windows::Win32::Foundation::{E_FAIL, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Texture2D,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows::core::{Error, GUID, Interface, Result};

pub struct Nv12 {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    /// Rows the Y plane takes in `data` (the coded height, e.g. 1088 for 1080p).
    pub rows: usize,
    pub data: Vec<u8>,
}

pub struct MfDecoder {
    transform: IMFTransform,
    /// (coded width, coded height, stride, visible width, visible height)
    layout: (usize, usize, usize, usize, usize),
    time: i64,
    /// Set when decoding on the GPU.
    gpu: Option<Gpu>,
}

fn subtype(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::H265 => MFVideoFormat_HEVC,
    }
}

fn start_mf() -> Result<()> {
    // SAFETY: plain COM/MF start-up calls; both may be repeated on a thread.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
    }
}

/// Synchronous decoders installed for the codec, best first. H.265 comes from
/// Microsoft's "HEVC Video Extensions"; there's no fixed CLSID for it.
fn find_decoders(codec: Codec) -> Result<Vec<IMFActivate>> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype(codec) };
    let (mut list, mut count) = (std::ptr::null_mut(), 0u32);
    // SAFETY: MFTEnumEx fills a CoTaskMem array of `count` activates, which we
    // take ownership of and then free.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            None,
            &mut list,
            &mut count,
        )?;
        let found = (0..count as usize).filter_map(|i| (*list.add(i)).take()).collect();
        CoTaskMemFree(Some(list as *const _));
        Ok(found)
    }
}

/// The GPU side of decoding: the device Media Foundation decodes with, and a
/// staging texture we copy each finished frame into to read it back.
struct Gpu {
    _manager: IMFDXGIDeviceManager,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

impl Gpu {
    /// Copies a decoded NV12 texture into memory: (row pitch, rows, bytes).
    /// Media Foundation's own Lock() on a GPU frame took ~10 ms per 1080p frame.
    fn read(&mut self, sample: &IMFSample) -> Result<(usize, usize, Vec<u8>)> {
        // SAFETY: D3D11 calls on our device; the staging texture stays mapped
        // only while we copy out of it.
        unsafe {
            let dxgi: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            let mut raw = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            let texture = ID3D11Texture2D::from_raw(raw);
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if !matches!(&self.staging, Some((_, w, h)) if (*w, *h) == (desc.Width, desc.Height)) {
                let staging_desc = D3D11_TEXTURE2D_DESC {
                    MipLevels: 1,
                    ArraySize: 1,
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                    ..desc
                };
                let mut staging = None;
                self.device.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
                self.staging = Some((staging.ok_or_else(|| Error::from(E_FAIL))?, desc.Width, desc.Height));
            }
            let staging = &self.staging.as_ref().unwrap().0;
            self.context.CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, dxgi.GetSubresourceIndex()?, None);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            // NV12 in one subresource: Y rows, then half as many U/V rows.
            let (pitch, rows) = (mapped.RowPitch as usize, desc.Height as usize);
            let data = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * rows * 3 / 2).to_vec();
            self.context.Unmap(staging, 0);
            Ok((pitch, rows, data))
        }
    }
}

/// A Direct3D 11 device, wrapped for Media Foundation, so decoders run on the
/// GPU's video engine. Without it they decode on the CPU (~12 ms per 1080p frame).
fn gpu_device_manager() -> Result<(IMFDXGIDeviceManager, ID3D11Device)> {
    // SAFETY: plain D3D11/MF calls; the returned manager owns the device.
    unsafe {
        let mut device = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device = device.ok_or_else(|| Error::from(E_FAIL))?;
        // Media Foundation uses the device from its own threads.
        let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.ok_or_else(|| Error::from(E_FAIL))?;
        manager.ResetDevice(&device, token)?;
        Ok((manager, device))
    }
}

/// Whether a decoder for the codec actually starts (for H.265 the extension can
/// be installed and still refuse a setup step, so finding one isn't enough).
pub fn has_decoder(codec: Codec) -> bool {
    MfDecoder::new(codec).is_ok()
}

impl MfDecoder {
    /// Must be called on the thread that will decode (COM is set up per thread).
    pub fn new(codec: Codec) -> Result<Self> {
        start_mf()?;
        // SAFETY: plain COM/MF calls; every object is owned by the returned decoder.
        unsafe {
            let transform: IMFTransform = match codec {
                Codec::H264 => CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?,
                Codec::H265 => find_decoders(codec)?.first().ok_or_else(|| Error::from(MF_E_TOPO_CODEC_NOT_FOUND))?.ActivateObject()?,
            };
            // No frame reordering delay. Some decoders don't take the setting; that's fine.
            let attributes = transform.GetAttributes().ok();
            if let Some(a) = &attributes {
                let _ = a.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
            }
            // Decode on the GPU when the decoder supports it; otherwise stay on the CPU.
            let d3d_aware = attributes.is_some_and(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0);
            let gpu = if d3d_aware {
                gpu_device_manager()
                    .and_then(|(manager, device)| {
                        transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
                        Ok(Gpu { context: device.GetImmediateContext()?, device, _manager: manager, staging: None })
                    })
                    .ok()
            } else {
                None
            };
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &subtype(codec))?;
            // The HEVC decoder won't take an output type without this (H.264's
            // doesn't care). It's the size we ask the PS5 for; if the stream
            // differs, the decoder's format-change path renegotiates.
            input.SetUINT64(&MF_MT_FRAME_SIZE, (1920u64 << 32) | 1080)?;
            transform.SetInputType(0, &input, 0)?;
            let mut decoder = MfDecoder { transform, layout: (0, 0, 0, 0, 0), time: 0, gpu };
            decoder.choose_output()?;
            decoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            decoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(decoder)
        }
    }

    /// Picks NV12 output and reads the frame layout. Called again whenever the
    /// decoder reports a format change (e.g. once it has parsed the SPS).
    fn choose_output(&mut self) -> Result<()> {
        // SAFETY: COM calls on objects we own.
        unsafe {
            for i in 0.. {
                let ty = self.transform.GetOutputAvailableType(0, i)?;
                if ty.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                    continue;
                }
                self.transform.SetOutputType(0, &ty, 0)?;
                let size = ty.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                let (w, h) = ((size >> 32) as usize, (size & 0xffff_ffff) as usize);
                let stride = ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(w, |s| s as i32 as usize);
                // The visible area, when it's smaller than the coded one (1080 of 1088 rows).
                let mut area = MFVideoArea::default();
                let bytes = std::slice::from_raw_parts_mut(&mut area as *mut _ as *mut u8, size_of::<MFVideoArea>());
                let (vw, vh) = match ty.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None) {
                    Ok(()) if area.Area.cx > 0 => (area.Area.cx as usize, area.Area.cy as usize),
                    _ => (w, h),
                };
                self.layout = (w, h, stride.max(w), vw.min(w), vh.min(h));
                return Ok(());
            }
            unreachable!("the loop only ends by returning")
        }
    }

    /// Feeds one H.264 frame and returns the pictures it produced (usually one).
    pub fn decode(&mut self, frame: &[u8]) -> Result<Vec<Nv12>> {
        // SAFETY: COM calls on objects we own; locked buffers are unlocked before use ends.
        unsafe {
            let input = MFCreateMemoryBuffer(frame.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            input.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(frame.as_ptr(), ptr, frame.len());
            input.Unlock()?;
            input.SetCurrentLength(frame.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&input)?;
            sample.SetSampleTime(self.time)?;
            self.time += 166_667; // 1/60 s in 100 ns units
            self.transform.ProcessInput(0, &sample, 0)?;

            let mut pictures = Vec::new();
            loop {
                let info = self.transform.GetOutputStreamInfo(0)?;
                let provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
                let out_sample = if provides {
                    None
                } else {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize)?)?;
                    Some(s)
                };
                let mut out = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(out_sample),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0;
                let result = self.transform.ProcessOutput(0, &mut out, &mut status);
                let produced = std::mem::ManuallyDrop::take(&mut out[0].pSample);
                drop(std::mem::ManuallyDrop::take(&mut out[0].pEvents));
                match result {
                    Ok(()) => {
                        if let Some(s) = produced {
                            pictures.push(self.read(&s)?);
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(pictures),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.choose_output()?,
                    Err(e) => return Err(e),
                }
            }
        }
    }

    fn read(&mut self, sample: &IMFSample) -> Result<Nv12> {
        let (_, rows, stride, width, height) = self.layout;
        if let Some(gpu) = &mut self.gpu {
            let (stride, rows, data) = gpu.read(sample)?;
            return Ok(Nv12 { width, height, stride, rows, data });
        }
        // SAFETY: the buffer stays locked while we copy out of it.
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            buffer.Unlock()?;
            // NV12 is the Y plane plus a half-height U/V plane; anything shorter
            // means the layout isn't what the media type said.
            if data.len() < stride * rows * 3 / 2 {
                return Err(Error::new(E_FAIL, format!("decoded frame is {} bytes, expected {}", data.len(), stride * rows * 3 / 2)));
            }
            Ok(Nv12 { width, height, stride, rows, data })
        }
    }

    /// True when the GPU does the decoding.
    pub fn on_gpu(&self) -> bool {
        self.gpu.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs Windows' decoders (H.265 needs HEVC Video Extensions), so run it by
    /// hand: cargo test -- --ignored decoders_start
    #[test]
    #[ignore]
    fn decoders_start() {
        for codec in [Codec::H264, Codec::H265] {
            if let Err(e) = MfDecoder::new(codec) {
                panic!("{codec:?}: {e}");
            }
        }
    }
}

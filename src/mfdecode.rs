//! Video decoding on the GPU with Windows Media Foundation: the built-in H.264
//! decoder, or the H.265 one from Microsoft's HEVC Video Extensions, in
//! low-latency mode (no frame reordering delay). Given our Direct3D 11 device,
//! the decoders use the GPU's video engine (~4 ms per 1080p frame, versus ~12
//! on the CPU) and leave each frame in a texture for render.rs to draw.

use crate::render;
use crate::video::Codec;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows::core::{Error, GUID, Interface, Result};

/// A decoded picture, still on the GPU.
pub struct Frame {
    /// Holding the sample stops the decoder reusing the texture until it's drawn.
    _sample: IMFSample,
    pub texture: ID3D11Texture2D,
    /// Decoders output into a texture array; this is the frame's slice.
    pub slice: u32,
    /// The picture's size, and the (possibly padded: 1088 rows for 1080p) surface size.
    pub visible: (u32, u32),
    pub coded: (u32, u32),
}

pub struct MfDecoder {
    transform: IMFTransform,
    /// Visible picture size, from the output type.
    visible: (u32, u32),
    time: i64,
    _manager: IMFDXGIDeviceManager,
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

/// Whether a GPU decoder for the codec actually starts (for H.265 the extension
/// can be installed and still refuse a setup step, so finding one isn't enough).
pub fn has_decoder(codec: Codec) -> bool {
    render::create_device().and_then(|device| MfDecoder::new(codec, &device)).is_ok()
}

impl MfDecoder {
    /// Must be called on the thread that will decode (COM is set up per thread).
    pub fn new(codec: Codec, device: &ID3D11Device) -> Result<Self> {
        start_mf()?;
        // SAFETY: plain COM/MF calls; every object is owned by the returned decoder.
        unsafe {
            let transform: IMFTransform = match codec {
                Codec::H264 => CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?,
                Codec::H265 => find_decoders(codec)?.first().ok_or_else(|| Error::from(MF_E_TOPO_CODEC_NOT_FOUND))?.ActivateObject()?,
            };
            let attributes = transform.GetAttributes()?;
            // No frame reordering delay. Some decoders don't take the setting; that's fine.
            let _ = attributes.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
            if attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                return Err(Error::new(E_FAIL, "this decoder can't use the GPU"));
            }
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or_else(|| Error::from(E_FAIL))?;
            manager.ResetDevice(device, token)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;

            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &subtype(codec))?;
            // The HEVC decoder won't take an output type without this (H.264's
            // doesn't care). It's the size we ask the PS5 for; if the stream
            // differs, the decoder's format-change path renegotiates.
            input.SetUINT64(&MF_MT_FRAME_SIZE, (1920u64 << 32) | 1080)?;
            transform.SetInputType(0, &input, 0)?;
            let mut decoder = MfDecoder { transform, visible: (0, 0), time: 0, _manager: manager };
            decoder.choose_output()?;
            decoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            decoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(decoder)
        }
    }

    /// Picks NV12 output and reads the visible size. Called again whenever the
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
                let (w, h) = ((size >> 32) as u32, size as u32);
                // The visible area, when it's smaller than the coded one (1080 of 1088 rows).
                let mut area = MFVideoArea::default();
                let bytes = std::slice::from_raw_parts_mut(&mut area as *mut _ as *mut u8, size_of::<MFVideoArea>());
                self.visible = match ty.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None) {
                    Ok(()) if area.Area.cx > 0 => (area.Area.cx as u32, area.Area.cy as u32),
                    _ => (w, h),
                };
                return Ok(());
            }
            unreachable!("the loop only ends by returning")
        }
    }

    /// Feeds one compressed frame and returns the pictures it produced (usually one).
    pub fn decode(&mut self, frame: &[u8]) -> Result<Vec<Frame>> {
        // SAFETY: COM calls on objects we own; the input buffer is unlocked
        // before it's used.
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

            let mut frames = Vec::new();
            loop {
                // With a GPU device the decoder provides its own (texture) samples.
                let mut out = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(None),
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
                            frames.push(self.frame(s)?);
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(frames),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.choose_output()?,
                    Err(e) => return Err(e),
                }
            }
        }
    }

    fn frame(&self, sample: IMFSample) -> Result<Frame> {
        // SAFETY: COM calls; GetResource hands us a reference we then own.
        unsafe {
            let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            let mut raw = std::ptr::null_mut();
            buffer.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            let texture = ID3D11Texture2D::from_raw(raw);
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            Ok(Frame {
                slice: buffer.GetSubresourceIndex()?,
                texture,
                _sample: sample,
                visible: self.visible,
                coded: (desc.Width, desc.Height),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a GPU and Windows' decoders (H.265 needs HEVC Video Extensions), so
    /// run it by hand: cargo test -- --ignored decoders_start
    #[test]
    #[ignore]
    fn decoders_start() {
        for codec in [Codec::H264, Codec::H265] {
            assert!(has_decoder(codec), "{codec:?} decoder didn't start on the GPU");
        }
    }
}

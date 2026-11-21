//! Video decoding with Windows Media Foundation: the built-in H.264 decoder, or
//! the H.265 one from Microsoft's HEVC Video Extensions, in low-latency mode
//! (no frame reordering delay). openh264 needed 10-16 ms per 1080p H.264 frame
//! at ~25 Mbit/s: too close to the 16.7 ms of a 60 fps frame.
//! Output is NV12: a Y plane, then one plane of interleaved U and V.

use crate::video::Codec;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows::core::{Error, GUID, Result};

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
            if let Ok(attributes) = transform.GetAttributes() {
                let _ = attributes.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
            }
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &subtype(codec))?;
            // The HEVC decoder won't take an output type without this (H.264's
            // doesn't care). It's the size we ask the PS5 for; if the stream
            // differs, the decoder's format-change path renegotiates.
            input.SetUINT64(&MF_MT_FRAME_SIZE, (1920u64 << 32) | 1080)?;
            transform.SetInputType(0, &input, 0)?;
            let mut decoder = MfDecoder { transform, layout: (0, 0, 0, 0, 0), time: 0 };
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

    fn read(&self, sample: &IMFSample) -> Result<Nv12> {
        let (_, rows, stride, width, height) = self.layout;
        // SAFETY: the buffer stays locked while we copy out of it.
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            buffer.Unlock()?;
            Ok(Nv12 { width, height, stride, rows, data })
        }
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

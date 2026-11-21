//! A play session: session request, ctrl connection and stream, then four threads.
//! - main: the window, showing decoded pictures;
//! - network: the stream (heartbeats, controller input, video assembly, audio decoding);
//! - DualSense reader;
//! - H.264 decoder.
//! Closing the window or pressing Ctrl+C ends the session with DISCONNECT.

use crate::audio::{self, Audio};
use crate::color;
use crate::credentials;
use crate::dualsense;
use crate::feedback::{self, ControllerState};
use crate::mfdecode::{self, MfDecoder};
use crate::video::Codec;
use crate::rpcrypt::RpCrypt;
use crate::session::{self, Ctrl};
use crate::stream::{self, Stream};
use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use minifb::{Window, WindowOptions};
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;
use std::error::Error;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

struct Picture {
    width: usize,
    height: usize,
    /// 0x00RRGGBB per pixel, as minifb wants.
    pixels: Vec<u32>,
}

#[derive(Default)]
struct DecodeStats {
    decoded: AtomicU64,
    errors: AtomicU64,
    /// Set by the decoder after an error; the picture stays broken until a keyframe.
    need_keyframe: AtomicBool,
    /// Total time spent decoding and converting colour, in microseconds.
    decode_us: AtomicU64,
    convert_us: AtomicU64,
    /// Frames skipped to catch up after falling behind.
    skipped: AtomicU64,
    /// Pictures converted for the window (some decoded frames may be passed over).
    converted: AtomicU64,
}

pub fn run(ps5: IpAddr, max_secs: u64) -> Result<(), Box<dyn Error>> {
    let creds = credentials::load()?;
    let nonce = session::request_session(ps5, &creds)?;
    println!("Step 1 OK: the PS5 accepted the session request.");
    // chiaki pauses here too ("PS4 doesn't always react right away"). Connecting
    // at once got the ctrl connection reset in 3 of 3 runs; with this, 3 of 3 worked.
    thread::sleep(Duration::from_millis(100));

    // H.265 looks better at the same bitrate, but Windows can only decode it with
    // Microsoft's HEVC Video Extensions installed.
    let codec = if mfdecode::has_decoder(Codec::H265) { Codec::H265 } else { Codec::H264 };
    println!("Codec: {codec:?}.");

    let mut ctrl = Ctrl::open(ps5, &creds, &nonce, codec)?;
    let server = match ctrl.server_type {
        Some(2) => "PS5".to_string(),
        Some(t) => format!("unexpected type {t}, so decryption is probably wrong"),
        None => "not reported".to_string(),
    };
    println!("Step 2 OK: control connection open. Server type: {server}.");

    // The stream needs the session ID, which the PS5 sends on ctrl first.
    let start = Instant::now();
    let session_id = loop {
        if start.elapsed() > Duration::from_secs(10) {
            return Err("PS5 sent no session ID within 10 s".into());
        }
        if let Some((msg_type, payload)) = ctrl.recv()? {
            if let Some(id) = ctrl.handle(msg_type, &payload)? {
                break id;
            }
        }
    };
    // From here ctrl only needs heartbeat replies, so it gets its own thread.
    thread::spawn(move || loop {
        let result = ctrl.recv().and_then(|m| m.map_or(Ok(None), |(t, p)| ctrl.handle(t, &p)));
        if let Err(e) = result {
            eprintln!("control connection: {e}");
            return;
        }
    });

    // The decoder starts first: setting it up on the GPU takes ~0.5 s, and frames
    // that pile up meanwhile would make it skip ahead (73 frames in one test).
    let (frames_tx, frames_rx) = mpsc::channel();
    let (pictures_tx, pictures_rx) = mpsc::sync_channel(2);
    let stats = Arc::new(DecodeStats::default());
    decoder_thread(codec, frames_rx, pictures_tx, stats.clone());

    let mut stream = Stream::start(ps5, &RpCrypt::for_auth(&nonce, &creds.morning), &session_id, codec)?;
    println!("Step 3 OK: stream connected (Takion handshake, key exchange, stream info).");

    // Audio is optional: the session still runs without an output device.
    // The output stream lives here, on the main thread, until the session ends.
    let _audio_output = match stream.audio_header {
        Some(header) => match audio::start_output(header) {
            Ok((output, buffer)) => {
                stream.audio = Some(Audio::new(header, buffer)?);
                println!("Audio: {} channels at {} Hz.", header.channels, header.rate);
                Some(output)
            }
            Err(e) => {
                eprintln!("No audio: {e}");
                None
            }
        },
        None => {
            eprintln!("No audio: the PS5 sent no audio header.");
            None
        }
    };
    let pad = controller_thread()?;
    println!("Step 4: DualSense found. Close the window or press Ctrl+C to end the session.");

    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::Relaxed))?;

    stream.video_out = Some(frames_tx);

    let net = {
        let stop = stop.clone();
        thread::spawn(move || network_loop(stream, pad, &stop, max_secs, &stats).map_err(|e| e.to_string()))
    };
    let shown = show_window(&pictures_rx, &stop, &net);
    stop.store(true, Ordering::Relaxed);
    let net_result = net.join().map_err(|_| "the network thread panicked")?;
    shown?;
    Ok(net_result?)
}

/// Stream upkeep and controller input, until `stop` or the time limit.
fn network_loop(
    mut stream: Stream,
    pad: Receiver<ControllerState>,
    stop: &AtomicBool,
    max_secs: u64,
    stats: &DecodeStats,
) -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let (mut last_heartbeat, mut last_report) = (Instant::now(), Instant::now());
    let mut buttons = 0;
    let result = loop {
        if stop.load(Ordering::Relaxed) {
            break Ok(());
        }
        // Time limit, also so a forgotten session doesn't run forever.
        if start.elapsed() > Duration::from_secs(max_secs) {
            println!("Reached the {max_secs} s limit.");
            break Ok(());
        }
        match pad.try_recv() {
            Ok(state) => {
                let pressed = state.buttons & !buttons;
                buttons = state.buttons;
                for (bit, name) in feedback::NAMES.iter().enumerate() {
                    if pressed >> bit & 1 == 1 {
                        println!("  pressed {name}");
                    }
                }
                stream.set_controller(state)?;
                continue;
            }
            Err(mpsc::TryRecvError::Disconnected) => break Err("lost the DualSense".into()),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if last_heartbeat.elapsed() >= Duration::from_secs(1) {
            stream.heartbeat()?;
            last_heartbeat = Instant::now();
        }
        if stats.need_keyframe.swap(false, Ordering::Relaxed) {
            stream.request_keyframe()?;
        }
        // Short wait so controller input goes out within a couple of milliseconds.
        if let Some((msg_type, raw)) = stream.next_message(Duration::from_millis(2))? {
            if msg_type == stream::MSG_DISCONNECT {
                break Err(format!("PS5 ended the stream: {}", stream::disconnect_reason(&raw)).into());
            }
        }
        if last_report.elapsed() >= Duration::from_secs(10) {
            let (audio_frames, concealed) = stream.audio.as_ref().map_or((0, 0), |a| (a.frames, a.concealed));
            let (missing, away) = stream.net_stats();
            let attempts = (stats.decoded.load(Ordering::Relaxed) + stats.errors.load(Ordering::Relaxed)).max(1);
            println!(
                "  {:>4.0}s  video: {:.1} Mbit/s, {} frames ({} rebuilt by FEC), {} lost, {} decoded, {} decode errors; \
                 audio: {} frames, {} concealed; {} MAC failures\n         \
                 network: {} packets missing on arrival, longest away from socket {:.1} ms; \
                 decoder: {:.1} ms decode + {:.1} ms colour per frame, {} frames behind, {} skipped to catch up",
                start.elapsed().as_secs_f32(),
                stream.video_bytes as f64 * 8.0 / start.elapsed().as_secs_f64() / 1e6,
                stream.frames,
                stream.frames_recovered(),
                stream.frames_lost,
                stats.decoded.load(Ordering::Relaxed),
                stats.errors.load(Ordering::Relaxed),
                audio_frames,
                concealed,
                stream.bad_macs,
                missing,
                away.as_secs_f64() * 1000.0,
                stats.decode_us.load(Ordering::Relaxed) as f64 / attempts as f64 / 1000.0,
                stats.convert_us.load(Ordering::Relaxed) as f64 / stats.converted.load(Ordering::Relaxed).max(1) as f64 / 1000.0,
                stream.frames.saturating_sub(attempts + stats.skipped.load(Ordering::Relaxed)),
                stats.skipped.load(Ordering::Relaxed),
            );
            last_report = Instant::now();
        }
    };
    stream.disconnect()?;
    println!("Sent DISCONNECT after {:.0} s.", start.elapsed().as_secs_f32());
    result
}

/// Reads the DualSense on its own thread and passes on each changed state.
fn controller_thread() -> Result<Receiver<ControllerState>, Box<dyn Error>> {
    let device = dualsense::open()?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = [0u8; 64];
        let mut last = None;
        loop {
            let n = match device.read_timeout(&mut buf, 1000) {
                Ok(n) => n,
                Err(e) => return eprintln!("DualSense read failed: {e}"),
            };
            let Some(state) = dualsense::parse(&buf[..n]) else { continue };
            if last != Some(state) {
                last = Some(state);
                if tx.send(state).is_err() {
                    return;
                }
            }
        }
    });
    Ok(rx)
}

/// Most frames the decoder may trail the stream by (100 ms at 60 fps) before it
/// jumps ahead. Without a cap, a slow stretch left the picture ~2 s behind.
const MAX_FRAMES_BEHIND: usize = 6;

/// Decodes frames into pictures. If the window falls behind, pictures are
/// dropped. Frames can't simply be dropped (each builds on the last), so when the
/// decoder lags too far it skips to the newest keyframe, or asks the PS5 for one.
fn decoder_thread(codec: Codec, frames: Receiver<Vec<u8>>, pictures: SyncSender<Picture>, stats: Arc<DecodeStats>) {
    let colour = colour_thread(pictures, stats.clone());
    thread::spawn(move || {
        let mut decoder = match VideoDecoder::new(codec) {
            Ok(d) => d,
            Err(e) => return eprintln!("could not start a video decoder: {e}"),
        };
        let mut waiting_for_keyframe = false;
        // The first frame carries the stream header (SPS/PPS), so it is never skipped.
        let mut fed_any = false;
        let is_keyframe = |f: &[u8]| codec.is_keyframe(f);
        while let Ok(first) = frames.recv() {
            let mut queue: Vec<Vec<u8>> = std::iter::once(first).chain(frames.try_iter()).collect();
            if fed_any && queue.len() > MAX_FRAMES_BEHIND {
                let newest_key = queue.iter().rposition(|f| is_keyframe(f));
                let skip = newest_key.unwrap_or(queue.len());
                queue.drain(..skip);
                stats.skipped.fetch_add(skip as u64, Ordering::Relaxed);
                waiting_for_keyframe = newest_key.is_none();
            }
            for frame in queue {
                if waiting_for_keyframe {
                    if !is_keyframe(&frame) {
                        stats.skipped.fetch_add(1, Ordering::Relaxed);
                        stats.need_keyframe.store(true, Ordering::Relaxed);
                        continue;
                    }
                    waiting_for_keyframe = false;
                }
                fed_any = true;
                decode_one(&mut decoder, &frame, &colour, &stats);
            }
        }
    });
}

/// A decoded frame, copied out of the decoder: one buffer holding the Y, U and
/// V planes, each given as (offset, row stride, sample step).
struct Yuv {
    width: usize,
    height: usize,
    data: Vec<u8>,
    planes: [(usize, usize, usize); 3],
}

/// Media Foundation when Windows has it (it always should); openh264 otherwise.
enum VideoDecoder {
    MediaFoundation(MfDecoder),
    OpenH264(Decoder),
}

impl VideoDecoder {
    fn new(codec: Codec) -> Result<Self, Box<dyn Error>> {
        match MfDecoder::new(codec) {
            Ok(d) => {
                let on = if d.on_gpu() { "GPU" } else { "CPU" };
                println!("Video decoder: Windows Media Foundation ({codec:?}, on the {on}).");
                Ok(VideoDecoder::MediaFoundation(d))
            }
            Err(e) if codec == Codec::H264 => {
                println!("Video decoder: openh264 (Media Foundation unavailable: {e}).");
                Ok(VideoDecoder::OpenH264(Decoder::new()?))
            }
            Err(e) => Err(format!("no {codec:?} decoder: {e}").into()),
        }
    }

    /// The pictures one frame produced, or an error for a broken frame.
    fn decode(&mut self, frame: &[u8]) -> Result<Vec<Yuv>, Box<dyn Error>> {
        match self {
            VideoDecoder::MediaFoundation(d) => Ok(d
                .decode(frame)?
                .into_iter()
                .map(|p| {
                    let uv = p.stride * p.rows; // the U/V plane follows the Y plane
                    Yuv { width: p.width, height: p.height, data: p.data, planes: [(0, p.stride, 1), (uv, p.stride, 2), (uv + 1, p.stride, 2)] }
                })
                .collect()),
            VideoDecoder::OpenH264(d) => {
                let Some(yuv) = d.decode(frame)? else { return Ok(Vec::new()) };
                let (width, height) = yuv.dimensions();
                let (ys, us, vs) = yuv.strides();
                let ch = height.div_ceil(2);
                let mut data = yuv.y()[..ys * height].to_vec();
                data.extend_from_slice(&yuv.u()[..us * ch]);
                data.extend_from_slice(&yuv.v()[..vs * ch]);
                let planes = [(0, ys, 1), (ys * height, us, 1), (ys * height + us * ch, vs, 1)];
                Ok(vec![Yuv { width, height, data, planes }])
            }
        }
    }
}

/// Converts decoded frames to pictures on its own thread, so decoding (the
/// slow part, 10-14 ms per 1080p frame) has the whole frame time to itself.
/// When it falls behind, frames are dropped before conversion: harmless,
/// unlike dropping them before decoding.
fn colour_thread(pictures: SyncSender<Picture>, stats: Arc<DecodeStats>) -> SyncSender<Yuv> {
    let (tx, rx) = mpsc::sync_channel::<Yuv>(1);
    thread::spawn(move || {
        for f in rx {
            let started = Instant::now();
            let planes = f.planes.map(|(offset, stride, step)| (&f.data[offset..], stride, step));
            let pixels = color::yuv420_to_pixels(planes, (f.width, f.height));
            stats.convert_us.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
            stats.converted.fetch_add(1, Ordering::Relaxed);
            let _ = pictures.try_send(Picture { width: f.width, height: f.height, pixels });
        }
    });
    tx
}

fn decode_one(decoder: &mut VideoDecoder, frame: &[u8], colour: &SyncSender<Yuv>, stats: &DecodeStats) {
    let started = Instant::now();
    let decoded = decoder.decode(frame);
    stats.decode_us.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
    match decoded {
        Ok(pictures) => {
            for yuv in pictures {
                if stats.decoded.load(Ordering::Relaxed) == 0 {
                    println!("Video: {}x{}.", yuv.width, yuv.height);
                }
                stats.decoded.fetch_add(1, Ordering::Relaxed);
                let _ = colour.try_send(yuv);
            }
        }
        Err(_) => {
            stats.errors.fetch_add(1, Ordering::Relaxed);
            // The network thread asks the PS5 for a fresh keyframe.
            stats.need_keyframe.store(true, Ordering::Relaxed);
        }
    }
}

/// The window always gets a buffer of exactly its own size, so minifb never
/// scales (its GDI stretch drops pixels, which made text jagged). We scale here
/// with a smoothing filter instead, and only when the window isn't the video size.
fn show_window<T>(pictures: &Receiver<Picture>, stop: &AtomicBool, net: &thread::JoinHandle<T>) -> Result<(), Box<dyn Error>> {
    // Without this, at display scaling above 100% Windows stretches the whole
    // window bitmap and blurs it. Measured on the dev PC: 125% scaling.
    // SAFETY: a plain Win32 call with a constant argument, made before any window exists.
    unsafe {
        use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let options = WindowOptions { resize: true, ..Default::default() };
    let mut window = Window::new("PS5 Remote", 1920, 1080, options)?;
    window.set_target_fps(0); // pictures pace the window, not minifb's limiter
    let mut resizer = Resizer::new();
    let mut buffer = Vec::new();
    while window.is_open() && !stop.load(Ordering::Relaxed) && !net.is_finished() {
        let (w, h) = window.get_size();
        match pictures.recv_timeout(Duration::from_millis(10)) {
            Ok(p) if w > 0 && h > 0 => {
                compose(&mut resizer, &p, w, h, &mut buffer)?;
                window.update_with_buffer(&buffer, w, h)?;
            }
            _ => window.update(),
        }
    }
    Ok(())
}

/// Size and offset of a `pw`x`ph` picture fitted into a `w`x`h` window,
/// keeping its aspect ratio.
fn fit(pw: usize, ph: usize, w: usize, h: usize) -> (usize, usize, usize, usize) {
    let scale = (w as f64 / pw as f64).min(h as f64 / ph as f64);
    let fw = ((pw as f64 * scale).round() as usize).clamp(1, w);
    let fh = ((ph as f64 * scale).round() as usize).clamp(1, h);
    (fw, fh, (w - fw) / 2, (h - fh) / 2)
}

/// Draws the picture into a `w`x`h` buffer, scaled to fit with black bars.
fn compose(resizer: &mut Resizer, p: &Picture, w: usize, h: usize, out: &mut Vec<u32>) -> Result<(), Box<dyn Error>> {
    let (fw, fh, x0, y0) = fit(p.width, p.height, w, h);
    let scaled: Vec<u32>;
    let pixels = if (fw, fh) == (p.width, p.height) {
        &p.pixels
    } else {
        // Resizing works per byte channel, so the byte order inside a pixel doesn't matter.
        let bytes: Vec<u8> = p.pixels.iter().flat_map(|px| px.to_le_bytes()).collect();
        let src = ImageRef::new(p.width as u32, p.height as u32, &bytes, PixelType::U8x4)?;
        let mut dst = Image::new(fw as u32, fh as u32, PixelType::U8x4);
        let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
        resizer.resize(&src, &mut dst, &options)?;
        scaled = dst.buffer().chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        &scaled
    };
    out.clear();
    out.resize(w * h, 0);
    for (y, row) in pixels.chunks_exact(fw).enumerate() {
        out[(y0 + y) * w + x0..][..fw].copy_from_slice(row);
    }
    Ok(())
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

    #[test]
    fn composes_without_scaling_when_sizes_match() {
        let p = Picture { width: 2, height: 1, pixels: vec![0x010203, 0x040506] };
        let mut out = Vec::new();
        compose(&mut Resizer::new(), &p, 2, 3, &mut out).unwrap();
        // 2x1 picture centred in a 2x3 window: black, picture, black.
        assert_eq!(out, [0, 0, 0x010203, 0x040506, 0, 0]);
    }
}

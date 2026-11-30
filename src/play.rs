//! A play session: session request, ctrl connection and stream, then threads:
//! - main: the window's message loop;
//! - network: the stream (heartbeats, controller input, video assembly, audio decoding);
//! - DualSense reader;
//! - video: decodes and draws, all on the GPU (mfdecode.rs, render.rs).
//! Closing the window or pressing Ctrl+C ends the session with DISCONNECT.

use crate::audio::{self, Audio};
use crate::credentials;
use crate::dualsense;
use crate::feedback::{self, ControllerState};
use crate::haptics::{self, Haptics};
use crate::mfdecode::{self, MfDecoder};
use crate::overlay;
use crate::render::{self, Renderer};
use crate::rpcrypt::RpCrypt;
use crate::session::{self, Ctrl};
use crate::stream::{self, Stream};
use crate::video::Codec;
use crate::psn;
use crate::window::{self, Window};
use std::error::Error;
use std::net::{IpAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;

#[derive(Default)]
struct VideoStats {
    decoded: AtomicU64,
    errors: AtomicU64,
    /// Set after a decode error; the picture stays broken until a keyframe.
    need_keyframe: AtomicBool,
    /// Total time spent decoding and drawing, in microseconds.
    decode_us: AtomicU64,
    draw_us: AtomicU64,
    drawn: AtomicU64,
    /// Frames skipped to catch up after falling behind.
    skipped: AtomicU64,
    /// For the stats overlay, set by the network loop each second: what the PS5
    /// sent, and the network round trip in microseconds (0: none yet).
    bits_per_sec: AtomicU64,
    rtt_us: AtomicU64,
}

pub fn run(ps5: IpAddr, max_secs: u64) -> Result<(), Box<dyn Error>> {
    // H.265 looks better at the same bitrate, but Windows can only decode it with
    // Microsoft's HEVC Video Extensions installed. Checked before the session
    // starts: setting up a GPU decoder takes ~0.5 s.
    let codec = if mfdecode::has_decoder(Codec::H265) { Codec::H265 } else { Codec::H264 };
    println!("Codec: {codec:?}.");

    let creds = credentials::load()?;
    let nonce = session::request_session(ps5, &creds)?;
    println!("Step 1 OK: the PS5 accepted the session request.");
    // chiaki pauses here too ("PS4 doesn't always react right away"). Connecting
    // at once got the ctrl connection reset in 3 of 3 runs; with this, 3 of 3 worked.
    thread::sleep(Duration::from_millis(100));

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

    // Video starts before the stream: setting it up on the GPU takes ~0.5 s, and
    // frames that pile up meanwhile would make it skip ahead (73 frames in one test).
    let window = Window::open("PS5 Remote", 1920, 1080)?;
    let (frames_tx, frames_rx) = mpsc::channel();
    let stats = Arc::new(VideoStats::default());
    let video = video_thread(codec, window.handle(), frames_rx, stats.clone());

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
    // Rumble and trigger effects go to the controller thread, which owns the device.
    let (pad_out, pad_commands) = mpsc::channel();
    // Haptics on the DualSense's own actuators (USB only); otherwise as rumble.
    let _haptics_output = match haptics::open_actuators() {
        Ok((output, queue)) => {
            stream.haptics = Some(Haptics::actuators(queue));
            println!("Haptics: on the DualSense's actuators.");
            Some(output)
        }
        Err(e) => {
            println!("Haptics: as rumble ({e}).");
            stream.haptics = Some(Haptics::rumble(pad_out.clone()));
            None
        }
    };
    stream.pad_out = Some(pad_out);
    let pad = controller_thread(pad_commands, stream.waker()?)?;
    println!("Step 4: DualSense found. Close the window or press Ctrl+C to end the session.");
    println!("Full screen: F11, Alt+Enter or double-click (Esc leaves). T: tearing on/off (less delay). S: stats on/off.");

    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::Relaxed))?;

    stream.video_out = Some(frames_tx);
    let net = {
        let (stop, stats) = (stop.clone(), stats.clone());
        thread::spawn(move || network_loop(stream, pad, &stop, max_secs, &stats).map_err(|e| e.to_string()))
    };
    let games = game_thread();
    while window.pump() && !stop.load(Ordering::Relaxed) && !net.is_finished() {
        if let Ok(game) = games.try_recv() {
            window.set_title(&game.title);
            window.set_icon(game.icon);
        }
        thread::sleep(Duration::from_millis(5));
    }
    stop.store(true, Ordering::Relaxed);
    let net_result = net.join().map_err(|_| "the network thread panicked")?;
    // The stream (and with it the frame channel) is gone, so the video thread
    // stops; it must be done with the window before the window closes.
    let _ = video.join();
    Ok(net_result?)
}

/// Stream upkeep and controller input, until `stop` or the time limit.
fn network_loop(
    mut stream: Stream,
    pad: Receiver<ControllerState>,
    stop: &AtomicBool,
    max_secs: u64,
    stats: &VideoStats,
) -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let (mut last_heartbeat, mut last_report) = (Instant::now(), Instant::now());
    let (mut buttons, mut last_bytes) = (0, 0);
    let result = loop {
        if stop.load(Ordering::Relaxed) {
            break Ok(());
        }
        // Time limit for test runs (`connect SECONDS`); u64::MAX means none.
        if start.elapsed() > Duration::from_secs(max_secs) {
            println!("Reached the {max_secs} s limit.");
            break Ok(());
        }
        match pad.try_recv() {
            Ok(state) => {
                stream.set_controller(state)?; // before the printing, which can be slow
                let pressed = state.buttons & !buttons;
                buttons = state.buttons;
                for (bit, name) in feedback::NAMES.iter().enumerate() {
                    if pressed >> bit & 1 == 1 {
                        println!("  pressed {name}");
                    }
                }
                continue;
            }
            Err(mpsc::TryRecvError::Disconnected) => break Err("lost the DualSense".into()),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if last_heartbeat.elapsed() >= Duration::from_secs(1) {
            let (bytes, rtt) = stream.link_stats();
            let bits = (bytes - last_bytes) as f64 * 8.0 / last_heartbeat.elapsed().as_secs_f64();
            stats.bits_per_sec.store(bits as u64, Ordering::Relaxed);
            stats.rtt_us.store(rtt.map_or(0, |rtt| rtt.as_micros().max(1) as u64), Ordering::Relaxed);
            last_bytes = bytes;
            stream.heartbeat()?; // the PS5's ack of it times the next round trip
            last_heartbeat = Instant::now();
        }
        if stats.need_keyframe.swap(false, Ordering::Relaxed) {
            stream.request_keyframe()?;
        }
        // Controller input doesn't wait this out: the DualSense thread ends the wait (Takion::waker).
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
                 audio: {} frames, {} concealed; haptics: {} packets, {} controller commands; {} MAC failures\n         \
                 network: {} packets missing on arrival, longest away from socket {:.1} ms; \
                 GPU: {:.1} ms decode + {:.1} ms draw per frame, {} frames behind, {} skipped to catch up",
                start.elapsed().as_secs_f32(),
                stream.video_bytes as f64 * 8.0 / start.elapsed().as_secs_f64() / 1e6,
                stream.frames,
                stream.frames_recovered(),
                stream.frames_lost,
                stats.decoded.load(Ordering::Relaxed),
                stats.errors.load(Ordering::Relaxed),
                audio_frames,
                concealed,
                stream.haptic_frames,
                stream.controller_commands,
                stream.bad_macs,
                missing,
                away.as_secs_f64() * 1000.0,
                stats.decode_us.load(Ordering::Relaxed) as f64 / attempts as f64 / 1000.0,
                stats.draw_us.load(Ordering::Relaxed) as f64 / stats.drawn.load(Ordering::Relaxed).max(1) as f64 / 1000.0,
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

/// The running game, for the window: its name and icon (see window::icon_from_image).
struct Game {
    title: String,
    icon: Option<isize>,
}

/// Follows what the PSN account is playing (polled every 10 s, gently on an
/// unofficial API). Needs `psn-login`.
fn game_thread() -> Receiver<Game> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let psn = match psn::Psn::sign_in() {
            Ok(Some(psn)) => psn,
            Ok(None) => return println!("Game name and icon: off (sign in with `ps5-remote psn-login`)."),
            Err(e) => return println!("Game name and icon: off ({e})."),
        };
        let (mut last, mut last_error) = (None, String::new());
        loop {
            match psn.now_playing() {
                Ok(playing) if playing != last => {
                    last = playing.clone();
                    let game = match playing {
                        Some(p) => Game {
                            title: p.name,
                            icon: p.icon_url.and_then(|url| {
                                let icon = psn::download(&url).and_then(|image| Ok(window::icon_from_image(&image)?));
                                icon.map_err(|e| println!("Game icon: {e}")).ok()
                            }),
                        },
                        None => Game { title: String::from("PS5 Remote"), icon: None },
                    };
                    if tx.send(game).is_err() {
                        return;
                    }
                }
                Ok(_) => {}
                // Said once, not every 10 s.
                Err(e) if e.to_string() != last_error => {
                    last_error = e.to_string();
                    println!("Game name: {e}");
                }
                Err(_) => {}
            }
            thread::sleep(Duration::from_secs(10));
        }
    });
    rx
}

/// Reads the DualSense on its own thread and passes on each changed state, waking
/// the network thread with `waker`; also writes the PS5's rumble and trigger
/// commands to it. Ends with the session (when `commands` closes), switching every effect off.
fn controller_thread(
    commands: Receiver<dualsense::Output>,
    waker: UdpSocket,
) -> Result<Receiver<ControllerState>, Box<dyn Error>> {
    let device = dualsense::open()?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = [0u8; 78];
        let mut last = None;
        // Which form output reports take depends on how the controller is connected.
        let (mut bluetooth, mut seq) = (false, 0u8);
        let mut write_failed = false;
        let mut send = |out: &dualsense::Output, bluetooth: bool| {
            let usb = dualsense::output_report(out);
            let written = if bluetooth {
                seq = seq.wrapping_add(1);
                device.write(&dualsense::bluetooth_report(&usb, seq))
            } else {
                device.write(&usb)
            };
            // Said once: a failing write fails every time.
            if let Err(e) = written {
                if !write_failed {
                    write_failed = true;
                    eprintln!("DualSense write failed: {e}");
                }
            }
        };
        loop {
            // Commands go out between reads; the DualSense reports every few
            // milliseconds, so none waits longer than that.
            loop {
                match commands.try_recv() {
                    Ok(out) => send(&out, bluetooth),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        for out in &dualsense::RESET {
                            send(out, bluetooth);
                        }
                        return;
                    }
                }
            }
            let n = match device.read_timeout(&mut buf, 10) {
                Ok(n) => n,
                Err(e) => return eprintln!("DualSense read failed: {e}"),
            };
            bluetooth |= dualsense::is_bluetooth_report(&buf[..n]);
            let Some(state) = dualsense::parse(&buf[..n]) else { continue };
            if last != Some(state) {
                last = Some(state);
                // The network side has gone; keep running until `commands` closes.
                let _ = tx.send(state);
                let _ = waker.send(&[0]);
            }
        }
    });
    Ok(rx)
}

/// Most frames the decoder may trail the stream by (100 ms at 60 fps) before it
/// jumps ahead. Without a cap, a slow stretch left the picture ~2 s behind.
const MAX_FRAMES_BEHIND: usize = 6;

/// Decodes and draws on the GPU until the stream ends (the frame channel closes).
fn video_thread(codec: Codec, window: isize, frames: Receiver<Vec<u8>>, stats: Arc<VideoStats>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        if let Err(e) = decode_and_draw(codec, HWND(window as *mut _), &frames, &stats) {
            eprintln!("video: {e}");
        }
    })
}

/// Frames can't simply be dropped (each builds on the last), so when decoding
/// lags too far it skips to the newest keyframe, or asks the PS5 for one.
fn decode_and_draw(codec: Codec, window: HWND, frames: &Receiver<Vec<u8>>, stats: &VideoStats) -> Result<(), Box<dyn Error>> {
    let device = render::create_device()?;
    let mut renderer = Renderer::new(&device, window)?;
    let mut decoder = MfDecoder::new(codec, &device)?;
    println!("Video: {codec:?}, decoded and drawn on the GPU.");
    let mut waiting_for_keyframe = false;
    // The first frame carries the stream header (SPS/PPS), so it is never skipped.
    let mut fed_any = false;
    // The overlay's line, remade each second from the frames drawn meanwhile.
    let (mut overlay, mut drawn, mut since) = (String::new(), 0u32, Instant::now());
    while let Ok(first) = frames.recv() {
        if since.elapsed() >= Duration::from_secs(1) {
            overlay = overlay::stats_text(
                drawn as f64 / since.elapsed().as_secs_f64(),
                stats.bits_per_sec.load(Ordering::Relaxed),
                stats.rtt_us.load(Ordering::Relaxed),
                render::TEARING.load(Ordering::Relaxed),
            );
            (drawn, since) = (0, Instant::now());
        }
        let mut queue: Vec<Vec<u8>> = std::iter::once(first).chain(frames.try_iter()).collect();
        if fed_any && queue.len() > MAX_FRAMES_BEHIND {
            let newest_key = queue.iter().rposition(|f| codec.is_keyframe(f));
            let skip = newest_key.unwrap_or(queue.len());
            queue.drain(..skip);
            stats.skipped.fetch_add(skip as u64, Ordering::Relaxed);
            waiting_for_keyframe = newest_key.is_none();
        }
        for frame in queue {
            if waiting_for_keyframe {
                if !codec.is_keyframe(&frame) {
                    stats.skipped.fetch_add(1, Ordering::Relaxed);
                    stats.need_keyframe.store(true, Ordering::Relaxed);
                    continue;
                }
                waiting_for_keyframe = false;
            }
            fed_any = true;
            let started = Instant::now();
            let decoded = decoder.decode(&frame);
            stats.decode_us.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
            let pictures = match decoded {
                Ok(p) => p,
                Err(_) => {
                    stats.errors.fetch_add(1, Ordering::Relaxed);
                    // The network thread asks the PS5 for a fresh keyframe.
                    stats.need_keyframe.store(true, Ordering::Relaxed);
                    continue;
                }
            };
            for picture in pictures {
                if stats.decoded.fetch_add(1, Ordering::Relaxed) == 0 {
                    println!("Video: {}x{}.", picture.visible.0, picture.visible.1);
                }
                let started = Instant::now();
                renderer.draw(&picture, &overlay)?;
                stats.draw_us.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
                stats.drawn.fetch_add(1, Ordering::Relaxed);
                drawn += 1;
            }
        }
    }
    Ok(())
}

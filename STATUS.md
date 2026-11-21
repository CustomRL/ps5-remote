# ps5-remote status

A PS5 Remote Play client in Rust, Windows first. Local network only for now.
Protocol details are ported from chiaki-ng, which is AGPL-3.0-only, so this
project must be AGPL-3.0 too if it is ever shared.

## Phases
1-6. Discovery, pairing, session, DualSense input, video, audio. **Done, verified.**
7. Wake from rest mode (`connect` does it). **Code done; not yet tested in rest mode.**
8. Picture quality and latency. **Done, verified:** 1080p60, 60 Mbit/s target,
   H.265 when Windows has a working HEVC decoder (else H.264), GPU decoding via
   Media Foundation + D3D11 (CPU fallback), smooth colour, DPI-aware 1:1 window, delay capped.
9. Video FEC (Cauchy Reed-Solomon, as chiaki-ng). **Done; unit-verified, no live loss yet.**
10. DualSense over Bluetooth. Not started (needs the controller paired to the PC).
11. Rumble and adaptive triggers. Started: chiaki-ng's message formats read.

## Files
- `discovery.rs` LAN search, WAKEUP; `regist.rs` pairing; `credentials.rs` keys in `%APPDATA%\ps5-remote\ps5.txt` (secret).
- `http.rs`, `rpcrypt.rs`, `session.rs` (TCP 9295); `takion.rs` (UDP 9296); `stream.rs` the stream protocol.
- `ecdh.rs`, `gkcrypt.rs`, `protobuf.rs`: stream crypto and wire format.
- `dualsense.rs` USB HID input; `feedback.rs` input packets.
- `video.rs` AV header, frame assembly, codec; `fec.rs` Reed-Solomon; `mfdecode.rs` Media Foundation; `color.rs` YUV to pixels.
- `audio.rs` Opus to cpal; `play.rs` the session runner (window, network, DualSense, decoder, colour threads).

## Verified (2026-11-21, real PS5 unless noted)
- 32 unit tests (+1 ignored that needs Windows' decoders: `cargo test -- --ignored decoders_start`).
  Vectors come from chiaki-ng's tests and from compiling chiaki-ng's C with gcc.
- H.265 at 1080p on the GPU: ~26 Mbit/s, decode 3.9 ms + colour 4.4 ms per frame,
  every frame decoded, 0 lost, 0 errors, 0 skipped, 0-1 frames behind.
- H.264 via Media Foundation: 61 s at ~26 Mbit/s, 0 loss, clean DISCONNECT.
- DualSense over USB with Steam running; audio 48 kHz stereo. The developer saw, heard and played.

## Known issues and shortcuts
- Killing the process (not Ctrl+C or closing the window) skips DISCONNECT;
  the PS5 then refuses new sessions for about a minute (reset, or 403 80108b10).
- The ctrl connection needs about 100 ms of pause after the session request.
- Burst loss on the dev PC came from the Intel I219-V settings: Receive Buffers
  256 -> 2048 and Energy Efficient Ethernet off fixed it (set by the developer).
- The stream socket waits with WSAPoll; per-call SO_RCVTIMEO died with os error 997.
- The HEVC decoder needs a frame size on its input type (1920x1080 is set).
- `ponytail:` shortcuts: data chunks acked unordered, 32-bit key positions, motion data idle.
- Not built: Bluetooth, touchpad touches, rumble, triggers, microphone, HDR.
- Audio: first two channels of the default device only, 48 kHz or no sound.
- k256 0.14's default features crash rustc 1.99; LNK4255 from openh264-sys2 is harmless.
- chiaki-ng's `psn-account-id.py` needs `$env:PYTHONUTF8 = "1"` on Windows.

## Next
- Developer judges H.265 quality and tests wake from rest mode.
- Phase 11 (rumble, triggers over USB), then phase 10 (Bluetooth).

## Commands
```
cargo test                             # unit tests (--release for the colour speed test)
cargo run                              # search the LAN for a PS5
cargo run -- pair <PIN> <ACCOUNT_ID>   # pair (Link Device screen open on the PS5)
cargo run --release -- connect [SECS]  # play (wakes the PS5); close the window or Ctrl+C to end
```

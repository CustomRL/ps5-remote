# ps5-remote status

A PS5 Remote Play client in Rust, Windows first. Local network only for now.
Protocol details are ported from chiaki-ng, which is AGPL-3.0-only, so this
project must be AGPL-3.0 too if it is ever shared.

## Phases
1-6. Discovery, pairing, session, DualSense input, video, audio. **Done, verified.**
7. Wake from rest mode (`connect` does it). **Code done; not yet tested in rest mode.**
8. Picture quality and latency. **Done, verified:** 1080p60, 60 Mbit/s target,
   H.265 when Windows has a working HEVC decoder (else H.264), delay capped.
   All on the GPU: Media Foundation decodes into D3D11 textures, the D3D11 video processor
   converts and scales, a flip-model swap chain presents. The developer confirmed it looks better.
9. Video FEC (Cauchy Reed-Solomon, as chiaki-ng). **Done; unit-verified, no live loss yet.**
10. DualSense over Bluetooth. **Code done (report 0x31, CRC-32 output); USB
    regression-checked; not yet tried over Bluetooth.**
11. Haptics, rumble, triggers, lights. **Haptics verified: the developer felt them** (on
    the DualSense's actuators via its sound device, channels 3-4; else as rumble).
    Triggers unverified: 2 min of play sent 1 trigger command. Light bar + player LEDs from pad info (type 9; PS5 says
    player 0 = centre LED): written without errors, colours not yet seen by the developer.
12. Window title and icon follow the game being played: the account's PSN presence, every
    10 s, after `psn-login` (PS5 discovery doesn't report it). **Developer confirmed title + icon.**

## Files
- `discovery.rs` LAN search, WAKEUP; `regist.rs` pairing; `credentials.rs` keys in `%APPDATA%\ps5-remote\ps5.txt` (secret).
- `http.rs`, `rpcrypt.rs`, `session.rs` (TCP 9295); `takion.rs` (UDP 9296); `stream.rs` the stream protocol.
- `ecdh.rs`, `gkcrypt.rs`, `protobuf.rs`: stream crypto and wire format.
- `dualsense.rs` USB HID input and output reports; `feedback.rs` input packets; `haptics.rs` haptics.
- `video.rs` AV header, frame assembly, codec; `fec.rs` Reed-Solomon.
- `mfdecode.rs` GPU decoding; `render.rs` GPU colour/scaling/present; `window.rs` the Win32 window.
- `psn.rs` PSN sign-in and presence via curl.exe (refresh token in `psn.txt`, secret); `audio.rs` Opus to cpal; `play.rs` the session runner (window, title, network, DualSense, video threads).

## Verified (2026-11-21, real PS5 unless noted)
- 35 unit tests (+1 ignored, needs the GPU: `cargo test -- --ignored decoders_start`); vectors from chiaki-ng.
- H.265 1080p, all on the GPU: ~30 Mbit/s, 0.4 ms decode + 0.4 ms draw of CPU time
  per frame, every frame decoded and drawn, 0 lost, 0 errors, 0 skipped, 0 behind.
- DualSense over USB with Steam running; audio 48 kHz stereo. The developer saw, heard and played.

## Known issues and shortcuts
- Killing the process (not Ctrl+C/closing the window) skips DISCONNECT; the PS5 then refuses sessions for ~1 min.
- The ctrl connection needs about 100 ms of pause after the session request.
- Dev PC burst loss: fixed by I219-V Receive Buffers 256 -> 2048 and Energy Efficient Ethernet off.
- Needs a Direct3D 11 GPU with video decode; the CPU decode path (openh264) is gone.
- `ponytail:` shortcuts: data chunks acked unordered, 32-bit key positions, motion data idle.
- Not built: touchpad touches, microphone, HDR, mute LED; audio plays
  on the default device's first two channels, 48 kHz or no sound.
- k256 0.14's default features crash rustc 1.99; chiaki-ng's `psn-account-id.py` needs `$env:PYTHONUTF8 = "1"`.

## Next
- All planned phases are built. Untested by the developer's choice: wake from rest
  mode (7), trigger resistance (11), Bluetooth (10). Test those first if they misbehave.

## Commands
```
cargo test                             # unit tests
cargo run                              # search the LAN for a PS5
cargo run -- pair <PIN> <ACCOUNT_ID>   # pair (Link Device screen open on the PS5)
cargo run --release -- connect [SECS]  # play (wakes the PS5); F11 = full screen (confirmed); close to end
```

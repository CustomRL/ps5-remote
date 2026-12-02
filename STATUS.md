# ps5-remote status

A PS5 Remote Play client in Rust, Windows first. Local network only for now.
Protocol details are ported from chiaki-ng (AGPL-3.0), so this project is
AGPL-3.0-only too (LICENSE). Public: https://github.com/CustomRL/ps5-remote

## Phases
1-7. Discovery, pairing, session, DualSense input, video, audio, waking from rest (`connect`). **Done, verified.**
8. Picture quality and latency. **Done, verified:** 1080p60, 100 Mbit/s target, H.265 if Windows
   has a working HEVC decoder (else H.264), delay capped, all on the GPU. Developer confirmed.
9-10. Video FEC (Reed-Solomon; unit-verified, no live loss yet); DualSense over Bluetooth (code done, untried).
11. Haptics on the DualSense's actuators (its sound device, channels 3-4; else rumble): **the developer
    felt them.** Triggers unverified (1 command in 2 min of play). Light bar + player LEDs from pad
    info (type 9; player 0 = centre LED). **Developer confirmed.**
12. Title and icon follow the game (PSN presence every 10 s, after `psn-login`). **Developer confirmed.**
13. Desktop shortcut "PS5 Remote" (no console; errors in a message box), F11 full screen. **Verified.**
14. Input lag: input wakes the network thread (waited 7 ms avg, 18 max); T toggles tearing. **Tested; feel unconfirmed.**
15. Stats corner (S): fps, Mbps, ping (the PS5's ack of our heartbeat). **Verified on screen; +0.1 ms draw.**
16. Quality: asks for 100 Mbit/s (PS5 still sent 32-36 in motion) and NVIDIA RTX Video Super Resolution
    for the upscale (driver accepts it; works once on in the NVIDIA app). **Look unconfirmed.**
17. Shareable zip (`package\package.ps1`; nothing of this PC's in it); first launch runs `setup`. **Setup untested end to end.**
    Shared networks: pairing also broadcasts SRC3 (the PS5 showing Link Device answers); connect picks the paired MAC.

## Files
- `discovery.rs` LAN search, WAKEUP; `regist.rs` pairing; `credentials.rs` keys in `%APPDATA%\ps5-remote\ps5.txt` (secret).
- `http.rs`, `rpcrypt.rs`, `session.rs` (TCP 9295); `takion.rs` (UDP 9296); `stream.rs` the stream protocol.
- `ecdh.rs`, `gkcrypt.rs`, `protobuf.rs`: stream crypto and wire format.
- `dualsense.rs` USB HID input and output reports; `feedback.rs` input packets; `haptics.rs` haptics.
- `video.rs` AV header, frame assembly, codec; `fec.rs` Reed-Solomon.
- `mfdecode.rs` GPU decoding; `render.rs` GPU colour/scaling/present; `overlay.rs` stats corner; `window.rs` the Win32 window.
- `bin/ps5-remote-app.rs` the launcher: `setup` (`setup.rs`) on an unpaired PC, then `connect` with no console.
- `psn.rs` PSN sign-in and presence via curl.exe (refresh token in `psn.txt`, secret); `audio.rs` Opus to cpal; `play.rs` the session runner (window, title, network, DualSense, video threads).

## Verified (2026-11-21, real PS5 unless noted)
- 45 unit tests (+3 ignored: `decoders_start` needs the GPU, two need a PSN sign-in; all pass).
- H.265 1080p on the GPU (~30 Mbit/s, 0 lost), DualSense over USB, 48 kHz audio: the developer saw, heard, played.

## Known issues and shortcuts
- Killing the process skips DISCONNECT (PS5 refuses sessions ~1 min); ctrl needs ~100 ms after the session request.
- Dev PC burst loss: fixed by I219-V Receive Buffers 256 -> 2048 and Energy Efficient Ethernet off.
- Fixed: play froze after 15-30 min (PS5 key position passed 2^32, every MAC failed). Unit-tested only.
- PSN access token lasts an hour and isn't renewed: in longer sessions the title stops following the game.
- `ponytail:` shortcuts: data chunks acked unordered, motion data idle. k256 0.14's default features crash rustc 1.99.
- Not built: CPU decoding (needs a D3D11 GPU), touchpad touches, microphone, HDR, mute LED; audio only on the default device's first 2 channels at 48 kHz.

## Next
- Play past 30 min (freeze fix); judge input lag and T. Untested by choice: triggers (11), Bluetooth (10).
- A tester on college internet: pairing timed out (isolated network or another student's PS5?). Not reproduced.

## Commands
```
cargo test                             # unit tests
cargo run                              # search the LAN for a PS5
cargo run -- pair <PIN> <ACCOUNT_ID>   # pair (Link Device screen open on the PS5)
cargo run --release -- psn-login       # PSN sign-in for the game name/icon (NPSSO on the clipboard)
cargo run --release -- connect [SECS]  # play until the window closes (wakes the PS5); F11 full screen, T tearing, S stats
cargo build --release                  # also updates what the desktop shortcut runs (target\release)
powershell -ExecutionPolicy Bypass -File package\package.ps1   # after committing: dist\PS5-Remote.zip to share
```

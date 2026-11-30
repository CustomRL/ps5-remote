# ps5-remote status

A PS5 Remote Play client in Rust, Windows first. Local network only for now.
Protocol details are ported from chiaki-ng (AGPL-3.0), so this project is
AGPL-3.0-only too (LICENSE). Public: https://github.com/CustomRL/ps5-remote

## Phases
1-6. Discovery, pairing, session, DualSense input, video, audio. **Done, verified.**
7. Wake from rest mode (`connect` does it). **Code done; not yet tested in rest mode.**
8. Picture quality and latency. **Done, verified:** 1080p60, 60 Mbit/s target, H.265 if Windows
   has a working HEVC decoder (else H.264), delay capped, all on the GPU. Developer confirmed.
9. Video FEC (Cauchy Reed-Solomon, as chiaki-ng). **Done; unit-verified, no live loss yet.**
10. DualSense over Bluetooth. **Code done (0x31 input, CRC-32 output); not yet tried over Bluetooth.**
11. Haptics, rumble, triggers, lights. **Haptics verified: the developer felt them** (on
    the DualSense's actuators via its sound device, channels 3-4; else as rumble).
    Triggers unverified: 2 min of play sent 1 trigger command. Light bar + player LEDs
    from pad info (type 9; PS5 says player 0 = centre LED). **Developer confirmed.**
12. Window title and icon follow the game being played: the account's PSN presence, every
    10 s, after `psn-login` (PS5 discovery doesn't report it). **Developer confirmed title + icon.**
13. Desktop shortcut "PS5 Remote" (no console; errors in a message box), F11 full screen. **Verified.**
14. Input lag: input wakes the network thread (waited 7 ms avg, 18 max); T toggles tearing. **Tested; feel unconfirmed.**
15. Stats corner (S): fps, Mbps, ping (the PS5's ack of our heartbeat). **Verified on screen; +0.1 ms draw.**

## Files
- `discovery.rs` LAN search, WAKEUP; `regist.rs` pairing; `credentials.rs` keys in `%APPDATA%\ps5-remote\ps5.txt` (secret).
- `http.rs`, `rpcrypt.rs`, `session.rs` (TCP 9295); `takion.rs` (UDP 9296); `stream.rs` the stream protocol.
- `ecdh.rs`, `gkcrypt.rs`, `protobuf.rs`: stream crypto and wire format.
- `dualsense.rs` USB HID input and output reports; `feedback.rs` input packets; `haptics.rs` haptics.
- `video.rs` AV header, frame assembly, codec; `fec.rs` Reed-Solomon.
- `mfdecode.rs` GPU decoding; `render.rs` GPU colour/scaling/present; `overlay.rs` stats corner; `window.rs` the Win32 window.
- `bin/ps5-remote-app.rs` the desktop launcher: runs `connect` with no console window.
- `psn.rs` PSN sign-in and presence via curl.exe (refresh token in `psn.txt`, secret); `audio.rs` Opus to cpal; `play.rs` the session runner (window, title, network, DualSense, video threads).

## Verified (2026-11-21, real PS5 unless noted)
- 44 unit tests (+2 ignored: `decoders_start` needs the GPU, `follows_what_is_playing` a PSN sign-in).
- H.265 1080p all on the GPU: ~30 Mbit/s, ~0.8 ms CPU per frame, 0 lost, 0 errors, 0 skipped, 0 behind.
- DualSense over USB with Steam running; audio 48 kHz stereo. The developer saw, heard and played.

## Known issues and shortcuts
- Killing the process skips DISCONNECT (PS5 refuses sessions ~1 min); ctrl needs ~100 ms after the session request.
- Dev PC burst loss: fixed by I219-V Receive Buffers 256 -> 2048 and Energy Efficient Ethernet off.
- Fixed: play froze after 15-30 min (PS5 key position passed 2^32, every MAC failed). Unit-tested only.
- PSN access token lasts an hour and isn't renewed: in longer sessions the title stops following the game.
- `ponytail:` shortcuts: data chunks acked unordered, motion data idle.
- Not built: CPU decoding (needs a D3D11 GPU), touchpad touches, microphone, HDR, mute LED; audio only on the default device's first 2 channels at 48 kHz.
- k256 0.14's default features crash rustc 1.99; chiaki-ng's `psn-account-id.py` needs `$env:PYTHONUTF8 = "1"`.

## Next
- Play past 30 min (freeze fix); judge input lag and T. Untested by choice: rest wake (7), triggers (11), Bluetooth (10).

## Commands
```
cargo test                             # unit tests
cargo run                              # search the LAN for a PS5
cargo run -- pair <PIN> <ACCOUNT_ID>   # pair (Link Device screen open on the PS5)
cargo run --release -- psn-login       # PSN sign-in for the game name/icon (NPSSO on the clipboard)
cargo run --release -- connect [SECS]  # play until the window closes (wakes the PS5); F11 full screen, T tearing, S stats
cargo build --release                  # also updates what the desktop shortcut runs (target\release)
```

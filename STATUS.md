# ps5-remote status

A PS5 Remote Play client in Rust, Windows first. Local network only for now.
Protocol details are ported from chiaki-ng, which is AGPL-3.0-only, so this
project must be AGPL-3.0 too if it is ever shared.

## Phases
1. Discovery: find the PS5 on the LAN. **Done, verified.**
2. Pairing: link with the PIN and save the keys. **Done, verified.**
3. Session: session request, ctrl, Takion stream (ECDH, GKCrypt, DISCONNECT). **Done, verified.**
4. Controller: DualSense input to the PS5. **Done, verified on the TV** (buttons, D-pad).
5. Video: 720p60 H.264 in a window. **Done, verified.**
6. Audio: Opus to the default output device. **Done, verified.**

## Files
- `discovery.rs` LAN search; `regist.rs` pairing; `credentials.rs` keys in `%APPDATA%\ps5-remote\ps5.txt` (secret).
- `http.rs` HTTP-style replies; `rpcrypt.rs` AES-CFB plus key tables extracted by script from chiaki-ng.
- `session.rs` session request and ctrl (TCP 9295); `takion.rs` UDP 9296; `stream.rs` the stream protocol.
- `ecdh.rs`, `gkcrypt.rs`, `protobuf.rs`: stream crypto and wire format.
- `dualsense.rs` USB HID input; `feedback.rs` input packets; `video.rs` AV header and frame assembly.
- `audio.rs`: Opus units to cpal playback. `play.rs`: the session runner (window, network, DualSense, decoder threads).

## Verified
- 21 unit tests pass. Vectors come from chiaki-ng's tests and from compiling
  chiaki-ng's C with gcc (session-key tables, input packet formatters).
- On 2026-11-21, against the real PS5:
  - `connect` held sessions with 0 MAC failures; back-to-back runs 5 s apart worked.
  - With Steam running, the DualSense opened over USB and the PS5 reacted to presses.
  - Video: 40 s at about 60 fps, 0 frames lost, all decoded, 0 decode errors.
    The developer saw the picture in the window, and input still worked alongside it.
  - Audio: 48 kHz stereo, about 100 frames/s, 0 concealed. The developer heard it.

## Untested
- Discovery reply in rest mode (620); waking from rest mode is not built.
- Picture recovery after packet loss: none happened in testing.

## Known issues and shortcuts
- Killing the process (not Ctrl+C or closing the window) skips DISCONNECT;
  the PS5 then refuses new sessions for about a minute (reset, or 403 80108b10).
- The ctrl connection needs about 100 ms of pause after the session request
  (reset in 3 of 3 runs without it; 3 of 3 worked with it).
- `ponytail:` shortcuts: no FEC (a frame missing a unit is dropped and a
  keyframe requested), data chunks acked unordered, congestion reports claim
  no loss, 32-bit key positions (about 4 GB per session), motion data idle.
- Not built: DualSense over Bluetooth, touchpad touches, rumble, adaptive triggers,
  microphone, waking from rest mode, resolutions other than 720p.
- Audio goes only to the first two channels of the default device. If the device
  won't take 48 kHz, the session runs without sound (it prints why).
- k256 0.14's default features crash rustc 1.99 (STATUS_HEAP_CORRUPTION).
- Linking prints LNK4255 from openh264-sys2; it's a harmless dependency warning.
- chiaki-ng's `psn-account-id.py` needs `$env:PYTHONUTF8 = "1"` on Windows.

## Next
- All six phases are done. Candidates: wake from rest mode, FEC for video,
  1080p, rumble and adaptive triggers, Bluetooth DualSense.

## Commands
```
cargo test                             # unit tests
cargo run                              # search the LAN for a PS5
cargo run -- pair <PIN> <ACCOUNT_ID>   # pair (Link Device screen open on the PS5)
cargo run --release -- connect [SECS]  # play; close the window or Ctrl+C to end
```

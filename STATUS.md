# ps5-remote status

A PS5 Remote Play client in Rust, Windows first. Local network only for now.
Protocol details are ported from chiaki-ng, which is AGPL-3.0-only, so this
project must be AGPL-3.0 too if it is ever shared.

## Phases
1-6. Discovery, pairing, session, DualSense input, video, audio. **Done, verified.**
7. Wake from rest mode (`connect` does it). **Code done; not yet tested in rest mode.**
8. 1080p60 at 40 Mbit/s, sharp DPI-aware window, smooth colour. **Done, verified.**
9. Video FEC (Cauchy Reed-Solomon, as chiaki-ng). **Done; unit-verified, no live loss yet.**
10. DualSense over Bluetooth. Not started (needs the controller paired to the PC).
11. Rumble and adaptive triggers. Started: chiaki-ng's message formats read.

## Files
- `discovery.rs` LAN search, WAKEUP; `regist.rs` pairing; `credentials.rs` keys in `%APPDATA%\ps5-remote\ps5.txt` (secret).
- `http.rs`, `rpcrypt.rs`, `session.rs` (TCP 9295); `takion.rs` (UDP 9296); `stream.rs` the stream protocol.
- `ecdh.rs`, `gkcrypt.rs`, `protobuf.rs`: stream crypto and wire format.
- `dualsense.rs` USB HID input; `feedback.rs` input packets.
- `video.rs` AV header and frame assembly; `fec.rs` Reed-Solomon; `color.rs` YUV to pixels.
- `audio.rs` Opus to cpal; `play.rs` the session runner (window, network, DualSense, decoder threads).

## Verified (2026-11-21, real PS5 unless noted)
- 30 unit tests. Vectors come from chiaki-ng's tests (incl. 6 recorded FEC cases)
  and from compiling chiaki-ng's C with gcc (session keys, input packets).
- Sessions: 0 MAC failures; back-to-back runs work; DISCONNECT on Ctrl+C or window close.
- DualSense over USB with Steam running; the PS5 reacts to presses.
- 1080p60: 0 lost, 0 decode errors over 31 s with the 4 MB receive buffer;
  the decoder keeps up (colour conversion < 8 ms per frame in release).
- Audio 48 kHz stereo, 0 concealed. The developer saw the picture and heard the sound.

## Known issues and shortcuts
- Killing the process (not Ctrl+C or closing the window) skips DISCONNECT;
  the PS5 then refuses new sessions for about a minute (reset, or 403 80108b10).
- The ctrl connection needs about 100 ms of pause after the session request.
- At 40 Mbit/s the stream needs the 4 MB receive buffer; with 64 KB it lost frames.
- At 15 Mbit/s the PS5 sent only ~3 Mbit/s on a still menu (blocky); at 40, ~6.
- `ponytail:` shortcuts: data chunks acked unordered, congestion reports claim
  no loss, 32-bit key positions (about 4 GB per session), motion data idle.
- Not built: Bluetooth, touchpad touches, rumble, triggers, microphone, HEVC.
- Audio: first two channels of the default device only, 48 kHz or no sound.
- k256 0.14's default features crash rustc 1.99 (STATUS_HEAP_CORRUPTION).
- Linking prints LNK4255 from openh264-sys2; harmless.
- chiaki-ng's `psn-account-id.py` needs `$env:PYTHONUTF8 = "1"` on Windows.

## Next
- Developer checks picture quality and tests wake from rest mode.
- Phase 11 (rumble, triggers over USB), then phase 10 (Bluetooth).

## Commands
```
cargo test                             # unit tests (cargo test --release for the speed test)
cargo run                              # search the LAN for a PS5
cargo run -- pair <PIN> <ACCOUNT_ID>   # pair (Link Device screen open on the PS5)
cargo run --release -- connect [SECS]  # play (wakes the PS5); close the window or Ctrl+C to end
```

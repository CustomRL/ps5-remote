# ps5-remote status

A PS5 Remote Play client in Rust, Windows first. Local network only for now.
Protocol details are ported from chiaki-ng, which is AGPL-3.0-only, so this
project must be AGPL-3.0 too if it is ever shared.

## Phases
1. Discovery: find the PS5 on the LAN. **Done, verified.**
2. Pairing: link with the PIN and save the keys. **Done, verified.**
3. Session: session request, ctrl connection, stream connection over Takion
   (ECDH, GKCrypt, clean DISCONNECT). **Done, verified.**
4. Controller: send DualSense input to the PS5. **Done, verified: the PS5
   reacted on the TV. Sticks and triggers were not checked separately.**
5. Video: decrypt, reassemble and decode the stream; show it in a window.
6. Audio.

## Files
- `discovery.rs`: LAN search. `regist.rs`: pairing. `credentials.rs`: keys in `%APPDATA%\ps5-remote\ps5.txt` (secret, never printed).
- `http.rs`: the PS5's HTTP-style replies. `rpcrypt.rs`: AES-CFB plus key tables extracted by script from chiaki-ng.
- `session.rs`: session request and ctrl connection (TCP 9295).
- `takion.rs`: Takion over UDP 9296. `stream.rs`: BIG, BANG, STREAMINFO, heartbeat, DISCONNECT.
- `ecdh.rs`: secp256k1. `gkcrypt.rs`: keystream and GMAC. `protobuf.rs`: minimal wire format.
- `dualsense.rs`: USB HID report 0x01 to a controller state. `feedback.rs`: states to input packets (sticks, plus a button-event history).

## Verified
- 13 unit tests pass. Vectors come from chiaki-ng's tests (IV, pairing key,
  ECDH, GKCrypt keystream and GMAC) and from compiling chiaki-ng's
  `bright_ambassador()` with gcc (all 32 rows of both session-key tables).
- On 2026-11-21, against the real PS5: `connect` streamed for 30 s, about
  270 video/audio packets per second with 0 MAC failures, then disconnected
  cleanly. Two back-to-back runs 5 s apart both worked.
- Input packets match bytes from compiling chiaki-ng's feedback.c formatters.
- `connect 20`, with Steam running: the DualSense opened over USB, the stream
  stayed up with input packets going out (0 MAC failures), and the run ended
  with DISCONNECT. No buttons were pressed in that run.
- `connect 60` run by the developer: every press was logged, the PS5 reacted
  on the TV, and the stream stayed up for 60 s with 0 MAC failures.

## Untested
- A discovery reply from a PS5 in rest mode (620). Waking from rest mode is not built.

## Known issues and shortcuts
- Ctrl+C now sends DISCONNECT. Killing the process any other way skips it,
  and the PS5 then refuses new sessions for about a minute (reset, or 403
  reason 80108b10).
- Not built yet: DualSense over Bluetooth, motion sensors, touchpad touches
  (the click works), rumble, adaptive triggers.
- The ctrl connection needs about 100 ms of pause after the session request.
  Connecting at once was reset in 3 of 3 runs; with the pause, 3 of 3 worked.
- `ponytail:` shortcuts: data chunks are acked unordered, congestion reports
  claim no loss, and key positions are 32-bit (about 4 GB per session).
- k256 0.14's default features crash rustc 1.99 (STATUS_HEAP_CORRUPTION), so
  only `arithmetic` and `ecdh` are enabled.
- chiaki-ng's `psn-account-id.py` crashes on Windows when its output is
  captured. Run it in a normal PowerShell window with `$env:PYTHONUTF8 = "1"`.

## Next
- Phase 5 (video). The reference is chiaki-ng `videoreceiver.c`,
  `frameprocessor.c`, `fec.c` and the AV packet parsing in `takion.c`.

## Commands
```
cargo test                             # unit tests
cargo run                              # search the LAN for a PS5
cargo run -- pair <PIN> <ACCOUNT_ID>   # pair (Link Device screen open on the PS5)
cargo run -- connect [SECONDS]         # play with the DualSense; Ctrl+C ends (max 600 s)
```

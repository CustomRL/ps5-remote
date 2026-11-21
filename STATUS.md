# ps5-remote status

A PS5 Remote Play client in Rust, Windows first. Local network only for now.
Protocol details are ported from chiaki-ng, which is AGPL-3.0-only, so this
project must be AGPL-3.0 too if it is ever shared.

## Phases
1. Discovery: find the PS5 on the LAN. **Done, verified.**
2. Pairing: link with the PIN and save the keys. **Done, verified.**
3. Session: session request, ctrl connection, stream connection over Takion
   (ECDH, GKCrypt, clean DISCONNECT). **Done, verified.**
4. Controller: send DualSense input to the PS5 and check it on the TV. Next.
5. Video: decrypt, reassemble and decode the stream; show it in a window.
6. Audio.

## Files
- `discovery.rs`: LAN search. `regist.rs`: pairing. `credentials.rs`: keys in `%APPDATA%\ps5-remote\ps5.txt` (secret, never printed).
- `http.rs`: the PS5's HTTP-style replies. `rpcrypt.rs`: AES-CFB plus key tables extracted by script from chiaki-ng.
- `session.rs`: session request and ctrl connection (TCP 9295).
- `takion.rs`: Takion over UDP 9296. `stream.rs`: BIG, BANG, STREAMINFO, heartbeat, DISCONNECT.
- `ecdh.rs`: secp256k1. `gkcrypt.rs`: keystream and GMAC. `protobuf.rs`: minimal wire format.

## Verified
- 13 unit tests pass. Vectors come from chiaki-ng's tests (IV, pairing key,
  ECDH, GKCrypt keystream and GMAC) and from compiling chiaki-ng's
  `bright_ambassador()` with gcc (all 32 rows of both session-key tables).
- On 2026-11-21, against the real PS5: `connect` streamed for 30 s, about
  270 video/audio packets per second with 0 MAC failures, then disconnected
  cleanly. Two back-to-back runs 5 s apart both worked.

## Untested
- A discovery reply from a PS5 in rest mode (620). Waking from rest mode is not built.

## Known issues and shortcuts
- Stopping `connect` early (Ctrl+C) skips DISCONNECT. The PS5 then keeps the
  session half-open for about a minute and refuses new ones (reset, or 403
  reason 80108b10).
- The ctrl connection needs about 100 ms of pause after the session request.
  Connecting at once was reset in 3 of 3 runs; with the pause, 3 of 3 worked.
- `ponytail:` shortcuts: data chunks are acked unordered, congestion reports
  claim no loss, and key positions are 32-bit (about 4 GB per session).
- k256 0.14's default features crash rustc 1.99 (STATUS_HEAP_CORRUPTION), so
  only `arithmetic` and `ecdh` are enabled.
- chiaki-ng's `psn-account-id.py` crashes on Windows when its output is
  captured. Run it in a normal PowerShell window with `$env:PYTHONUTF8 = "1"`.

## Next
- Phase 4: the CONTROLLERCONNECTION message, then feedback-state packets with
  DualSense input. The reference is chiaki-ng `lib/src/feedback.c`,
  `feedbacksender.c` and `controller.c`.

## Commands
```
cargo test                             # unit tests
cargo run                              # search the LAN for a PS5
cargo run -- pair <PIN> <ACCOUNT_ID>   # pair (Link Device screen open on the PS5)
cargo run -- connect                   # full session for 30 s
```

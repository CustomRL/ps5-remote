# ps5-remote status

A PS5 Remote Play client in Rust, Windows first. Local network only for now.
Protocol details are ported from chiaki-ng, which is AGPL-3.0-only, so this
project must be AGPL-3.0 too if it is ever shared.

## Phases
1. Discovery: find the PS5 on the LAN. **Done, verified on the real PS5.**
2. Pairing: link with the PIN from the PS5 and save the keys. **Done, verified on the real PS5.**
3. Session: wake from rest mode, start a session, encrypted UDP stream handshake.
4. Controller: send DualSense input to the PS5 and check it on the TV.
5. Video: decode the stream and show it in a window.
6. Audio.

## Files
- `src/discovery.rs`: `SRCH` broadcast to UDP 9302 (200 = awake, 620 = rest mode).
- `src/http.rs`: parses the PS5's HTTP-style replies and `Key: value` bodies.
- `src/rpcrypt.rs`: AES-128-CFB with an HMAC-SHA256 IV and the PS5 key tables, extracted by script from chiaki-ng `lib/src/rpcrypt.c`.
- `src/regist.rs`: UDP `SRC3`/`RES3` on 9295, then an HTTP POST to `/sie/ps5/rp/sess/rgst`.
- `src/main.rs`: CLI. On success, `pair` writes credentials to `%APPDATA%\ps5-remote\ps5.txt`. They are never printed or committed.

## Verified
- 5 unit tests pass, including chiaki-ng's PS5 vectors for the IV and the pairing key.
- On 2026-11-21, discovery found the PS5 (wired, same network) and reported it as Ready.
- On 2026-11-21, `pair` linked with the PS5 and saved all 5 fields. This also
  confirms the obfuscation step ("aeropause"), which has no test vector.
- `pair` accepts the PIN as `1234 5678` or `12345678` and rejects bad PINs.

## Untested
- A discovery reply from a PS5 in rest mode (620). Only the parser test covers it.

## Known issues
- chiaki-ng's `psn-account-id.py` crashes on Windows when its output is
  captured. Run it in a normal PowerShell window with `$env:PYTHONUTF8 = "1"`.

## Next
- Phase 3 (session). The reference is chiaki-ng `lib/src/session.c`, `ctrl.c` and `takion.c`.

## Commands
```
cargo test                             # unit tests
cargo run                              # search the LAN for a PS5
cargo run -- pair <PIN> <ACCOUNT_ID>   # pair (Link Device screen open on the PS5)
```

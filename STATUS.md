# ps5-remote status

A PS5 Remote Play client in Rust, Windows first. Local network only for now.
Protocol details are ported from chiaki-ng, which is AGPL-3.0-only, so this
project must be AGPL-3.0 too if it is ever shared.

## Phases
1. Discovery: find the PS5 on the LAN. **Done, verified on the real PS5.**
2. Pairing: link with the PIN and save the keys. **Done, verified on the real PS5.**
3. Session:
   a. Session request (returns a nonce). **Done, verified.**
   b. Control connection (encrypted messages, heartbeats). **Done, verified.**
   c. Stream connection over UDP (ECDH handshake, clean disconnect). Next.
4. Controller: send DualSense input to the PS5 and check it on the TV.
5. Video: decode the stream and show it in a window.
6. Audio.

## Files
- `src/discovery.rs`: `SRCH` broadcast to UDP 9302 (200 = awake, 620 = rest mode).
- `src/http.rs`: reads and parses the PS5's HTTP-style replies.
- `src/rpcrypt.rs`: AES-128-CFB with an HMAC-SHA256 IV, plus PS5 key tables extracted by script from chiaki-ng `lib/src/rpcrypt.c`.
- `src/regist.rs`: pairing (UDP `SRC3`/`RES3`, then POST `/sie/ps5/rp/sess/rgst`).
- `src/credentials.rs`: saves and loads `%APPDATA%\ps5-remote\ps5.txt`. Secrets: never printed or committed.
- `src/session.rs`: GET `/sie/ps5/rp/sess/init`, then the ctrl connection on TCP 9295.
- `src/main.rs`: CLI.

## Verified
- 6 unit tests pass. Vectors come from chiaki-ng's tests (IV, pairing key) and
  from compiling chiaki-ng's `bright_ambassador()` with gcc (session key).
- On 2026-11-21, against the real PS5: discovery, pairing, and `connect`.
  `connect` got the session nonce, server type PS5 (this proves the
  decryption), a valid session ID, and heartbeats every 5 s for 30 s.

## Untested
- A discovery reply from a PS5 in rest mode (620). Waking from rest mode is not built.

## Known issues
- There is no clean disconnect yet (it needs 3c), so the PS5 keeps each
  session half-open for about a minute. A `connect` in that window gets
  either a control-connection reset or HTTP 403 with reason 80108b10.
  Wait about 90 s between runs.
- chiaki-ng's `psn-account-id.py` crashes on Windows when its output is
  captured. Run it in a normal PowerShell window with `$env:PYTHONUTF8 = "1"`.

## Next
- 3c: Takion (UDP), ECDH and gkcrypt. The reference is chiaki-ng
  `lib/src/takion.c`, `streamconnection.c`, `ecdh.c` and `gkcrypt.c`.

## Commands
```
cargo test                             # unit tests
cargo run                              # search the LAN for a PS5
cargo run -- pair <PIN> <ACCOUNT_ID>   # pair (Link Device screen open on the PS5)
cargo run -- connect                   # session + ctrl for 30 s
```

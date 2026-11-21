# ps5-remote status

A PS5 Remote Play client in Rust, Windows first. Local network only for now.
Protocol details are ported from chiaki-ng, which is AGPL-3.0-only, so this
project must be AGPL-3.0 too if it is ever shared.

## Phases
1. Discovery: find the PS5 on the LAN. **Done, verified on the real PS5.**
2. Pairing: link with the PIN from the PS5 and save the keys. Needs the PSN account ID.
3. Session: wake from rest mode, start a session, encrypted UDP stream handshake.
4. Controller: send DualSense input to the PS5 and check it on the TV.
5. Video: decode the stream and show it in a window.
6. Audio.

## Phase 1: discovery
- `src/discovery.rs` broadcasts `SRCH` to UDP 9302 and parses the replies
  (200 = awake, 620 = rest mode). `src/main.rs` prints what it finds.
- Verified: the reply parser test passes, and on 2026-11-21 `cargo run` found
  the PS5 (wired, same network) and reported it as Ready.
- Untested: a reply from a PS5 in rest mode (620). Only the parser test covers it.
- An earlier run found nothing because the PS5 was switched off.

## Known issues
- None.

## Next
- Phase 2 (pairing). Needs the PSN account ID, which chiaki-ng's
  `scripts/psn-account-id.py` can fetch, and a PIN from the PS5.

## Commands
```
cargo test   # parser test
cargo run    # search the LAN for a PS5
```

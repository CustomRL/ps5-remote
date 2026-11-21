# ps5-remote status

A PS5 Remote Play client in Rust, Windows first. Local network only for now.
Protocol details are ported from chiaki-ng, which is AGPL-3.0-only, so this
project must be AGPL-3.0 too if it is ever shared.

## Phases
1. Discovery: find the PS5 on the LAN. **Code done; not yet seen working.**
2. Pairing: link with the PIN from the PS5 and save the keys. Needs the PSN account ID.
3. Session: wake from rest mode, start a session, encrypted UDP stream handshake.
4. Controller: send DualSense input to the PS5 and check it on the TV.
5. Video: decode the stream and show it in a window.
6. Audio.

## Phase 1: discovery
- `src/discovery.rs` broadcasts `SRCH` to UDP 9302 and parses the replies
  (200 = awake, 620 = rest mode). `src/main.rs` prints what it finds.
- Verified: unit test for the reply parser passes.
- Untested: live discovery. On 2026-11-21 nothing answered, including with
  chiaki's local port 9303, a subnet broadcast and 3 retries. The PC has one
  wired adapter on a Private network, and the firewall is at default settings.

## Known issues
- No PS5 replies to discovery yet. Possible causes: PS5 off, or in rest mode
  without network; PS5 on another network or a guest Wi-Fi; the router
  blocking traffic between Wi-Fi and wired devices.

## Next
- Confirm the PS5 is on and on the same network, then run again.
- Then phase 2 (pairing).

## Commands
```
cargo test   # parser test
cargo run    # search the LAN for a PS5
```

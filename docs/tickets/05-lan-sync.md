# 05: Zero-Cloud LAN Sync via mDNS Discovery, SPAKE2 PIN Pairing, and `Noise_XX` TCP Transport

**What to build:** Enable link-local clipboard synchronization across paired Blip **Peers** with zero cloud dependencies: discover peers via `mdns-sd`, run keyboard-driven `/pair` and `/peers` commands to execute SPAKE2 PIN authentication and exchange/persist `ed25519-dalek` long-term identities in SQLite, transport encrypted clipboard entries over `snow` (`Noise_XX`) TCP streams with `5s` timeouts and `1 MiB` frame caps, ignore incoming items matching the current top-of-stack SQLite hash, and never re-broadcast incoming remote items.

**Blocked by:** 03: Bounded 200-Item SQLite History Store and Secure OS Clipboard Watchers, 04: Keyboard-Driven `nucleo-matcher` Fuzzy Picker UI and 5-Stage Paste Simulation Pipeline

**Status:** ready-for-agent

- [ ] `mdns-sd` advertises and browses `_blip-sync._tcp.local.` link-local peers on the background `tokio` runtime.
- [ ] `/pair` and `/pair <peer> <pin>` commands complete a `spake2` PIN handshake (`5s` timeout) to authenticate and persist mutual `ed25519-dalek` public keys in SQLite (`trusted_peers`).
- [ ] Paired peers exchange local clipboard entries over `snow` `Noise_XX` TCP streams (`5s` I/O timeouts, `1 MiB` max payload), verifying peer static identity against trusted `ed25519` keys.
- [ ] Incoming entries are ignored when their hash matches the current top of the SQLite history stack and are persisted with `origin = 'remote'` so they are never re-broadcast to peers.

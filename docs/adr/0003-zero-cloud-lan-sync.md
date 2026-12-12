# ADR 0003: Zero-Cloud `SPAKE2` + `Noise_XX` LAN Sync

- **Status:** Accepted
- **Context:** Cross-device clipboard sync between macOS and Windows should work on local Wi-Fi without cloud accounts, manual IP entry, or Windows Firewall prompts.
- **Decision:** Discover peers via mDNS (`_blip-sync._tcp.local.`) and UDP `:4243` beacons with stateful pinhole `BEACON_ACK` replies; pair using a 6-digit `SPAKE2` (`Ed25519Group`) exchange to pin `Ed25519` public keys; and sync text clips over `Noise_XX_25519_ChaChaPoly_BLAKE2s` TCP streams.
- **Consequences:** Zero external servers, mutual authentication with forward secrecy, and local-only image retention (`entry_images` excluded from sync).

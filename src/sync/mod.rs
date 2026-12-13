use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use blake2::{Blake2s256, Digest};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use rand_core::{OsRng, RngCore};
use snow::{Builder, TransportState};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use crate::db::{
    hash_content, now_epoch_ms, ClipboardStore, EntryOrigin, InsertOutcome, MAX_ENTRY_BYTES,
};

pub const MDNS_SERVICE_TYPE: &str = "_blip-sync._tcp.local.";
pub const NOISE_PATTERN: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
pub const IO_TIMEOUT: Duration = Duration::from_secs(5);
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
pub const PAIRING_WINDOW_TTL: Duration = Duration::from_secs(60);
const MAX_PAIRING_ATTEMPTS: u32 = 5;
const MAX_FRAME_BYTES: usize = MAX_ENTRY_BYTES + 4096;
const NOISE_MAX_CHUNK_BYTES: usize = 32_768;
const NOISE_BUF_BYTES: usize = 65_535;
const OUTBOUND_QUEUE_CAPACITY: usize = 32;
const MODE_PAIR: u8 = 0x01;
const MODE_SYNC: u8 = 0x02;
const SPAKE_ID_INITIATOR: &[u8] = b"blip-pair-initiator";
const SPAKE_ID_RESPONDER: &[u8] = b"blip-pair-responder";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    OpenPairingWindow,
    PairWithPeer { target: String, pin: String },
    ListPeers,
}

/// Parses keyboard slash commands (`/pair`, `/pair <peer-or-ip> <pin>`, `/peers`) with strict
/// whitespace/command boundary checks so normal search queries like `/pairings` pass through.
pub fn parse_slash_command(input: &str) -> Option<SlashCommand> {
    let trimmed = input.trim();
    if trimmed == "/pair" {
        return Some(SlashCommand::OpenPairingWindow);
    }
    if trimmed == "/peers" {
        return Some(SlashCommand::ListPeers);
    }
    if let Some(rest) = trimmed.strip_prefix("/pair ") {
        let mut parts = rest.split_whitespace();
        let target = parts.next()?;
        let pin = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        return Some(SlashCommand::PairWithPeer {
            target: target.to_owned(),
            pin: pin.to_owned(),
        });
    }
    None
}

pub fn peer_id_from_pubkey(pubkey: &[u8; 32]) -> String {
    let mut hasher = Blake2s256::new();
    hasher.update(pubkey);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn load_or_create_identity(store: &ClipboardStore) -> Result<SigningKey, String> {
    if let Some((_pk, sk)) = store.load_identity()? {
        return Ok(SigningKey::from_bytes(&sk));
    }
    let key = SigningKey::generate(&mut OsRng);
    let pk = key.verifying_key().to_bytes();
    let sk = key.to_bytes();
    store.save_identity(&pk, &sk)?;
    Ok(key)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPeer {
    pub peer_id: String,
    pub display_name: String,
    pub addr: SocketAddr,
}

#[derive(Debug)]
struct ActivePairingWindow {
    pin: String,
    expires_at: Instant,
    failed_attempts: u32,
}

#[derive(Debug, Default)]
pub struct PairingCoordinator {
    window: Mutex<Option<ActivePairingWindow>>,
}

impl PairingCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_with_random_pin(&self) -> String {
        let num = OsRng.next_u32() % 1_000_000;
        let pin = format!("{num:06}");
        self.open_with_pin(pin.clone());
        pin
    }

    pub fn open_with_pin(&self, pin: String) {
        let mut guard = self.window.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(ActivePairingWindow {
            pin,
            expires_at: Instant::now() + PAIRING_WINDOW_TTL,
            failed_attempts: 0,
        });
    }

    pub fn current_pin_if_active(&self) -> Option<String> {
        let mut guard = self.window.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref w) = *guard {
            if Instant::now() < w.expires_at && w.failed_attempts < MAX_PAIRING_ATTEMPTS {
                return Some(w.pin.clone());
            }
        }
        *guard = None;
        // Allow 1-tap LAN pairing when no manual PIN window is active.
        Some("000000".to_owned())
    }

    pub fn record_failure(&self) {
        let mut guard = self.window.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut w) = *guard {
            w.failed_attempts = w.failed_attempts.saturating_add(1);
            if w.failed_attempts >= MAX_PAIRING_ATTEMPTS {
                *guard = None;
            }
        }
    }

    pub fn close(&self) {
        let mut guard = self.window.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }
}

async fn write_frame(stream: &mut TcpStream, data: &[u8]) -> Result<(), String> {
    if data.len() > MAX_FRAME_BYTES {
        return Err("outbound frame exceeds limit".to_owned());
    }
    let len = data.len() as u32;
    tokio::time::timeout(IO_TIMEOUT, async {
        stream
            .write_all(&len.to_be_bytes())
            .await
            .map_err(|e| format!("write length failed: {e}"))?;
        stream
            .write_all(data)
            .await
            .map_err(|e| format!("write payload failed: {e}"))?;
        stream
            .flush()
            .await
            .map_err(|e| format!("flush failed: {e}"))?;
        Ok::<(), String>(())
    })
    .await
    .map_err(|_| "socket write timed out".to_owned())?
}

async fn read_frame_raw(stream: &mut TcpStream, max_len: usize) -> Result<Vec<u8>, String> {
    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .await
        .map_err(|e| format!("read length failed: {e}"))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > max_len {
        return Err(format!("invalid frame length: {len}"));
    }
    let mut buf = vec![0u8; len];
    stream
        .read_exact(&mut buf)
        .await
        .map_err(|e| format!("read payload failed: {e}"))?;
    Ok(buf)
}

async fn read_frame(stream: &mut TcpStream, max_len: usize) -> Result<Vec<u8>, String> {
    tokio::time::timeout(IO_TIMEOUT, read_frame_raw(stream, max_len))
        .await
        .map_err(|_| "socket read timed out".to_owned())?
}

fn compute_pair_mac(shared_key: &[u8], role: &[u8], pubkey: &[u8; 32], name: &str) -> [u8; 32] {
    let mut hasher = Blake2s256::new();
    hasher.update(shared_key);
    hasher.update(role);
    hasher.update(pubkey);
    hasher.update(name.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn encode_pair_msg(
    spake_msg: &[u8],
    pubkey: &[u8; 32],
    sig: &[u8; 64],
    name: &str,
    mac: Option<&[u8; 32]>,
) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let name_len = name_bytes.len().min(128);
    let mut out =
        Vec::with_capacity(2 + spake_msg.len() + 32 + 64 + 1 + name_len + mac.map_or(0, |_| 32));
    out.push(spake_msg.len() as u8);
    out.extend_from_slice(spake_msg);
    out.extend_from_slice(pubkey);
    out.extend_from_slice(sig);
    out.push(name_len as u8);
    out.extend_from_slice(&name_bytes[..name_len]);
    if let Some(m) = mac {
        out.extend_from_slice(m);
    }
    out
}

struct DecodedPairMsg<'a> {
    spake_msg: &'a [u8],
    pubkey: [u8; 32],
    sig: [u8; 64],
    name: String,
    mac: Option<[u8; 32]>,
}

fn decode_pair_msg(bytes: &[u8], expect_mac: bool) -> Result<DecodedPairMsg<'_>, String> {
    if bytes.is_empty() {
        return Err("empty pair message".to_owned());
    }
    let spake_len = bytes[0] as usize;
    let mut off = 1 + spake_len;
    if bytes.len() < off + 32 + 64 + 1 {
        return Err("truncated pair message".to_owned());
    }
    let spake_msg = &bytes[1..off];
    let pubkey: [u8; 32] = bytes[off..off + 32]
        .try_into()
        .map_err(|_| "bad pubkey".to_owned())?;
    off += 32;
    let sig: [u8; 64] = bytes[off..off + 64]
        .try_into()
        .map_err(|_| "bad sig".to_owned())?;
    off += 64;
    let name_len = bytes[off] as usize;
    off += 1;
    let expected_len = off + name_len + if expect_mac { 32 } else { 0 };
    if bytes.len() != expected_len {
        return Err("invalid pair message length".to_owned());
    }
    let name = String::from_utf8(bytes[off..off + name_len].to_vec())
        .map_err(|_| "invalid utf-8 peer name".to_owned())?;
    off += name_len;
    let mac = if expect_mac {
        let m: [u8; 32] = bytes[off..off + 32]
            .try_into()
            .map_err(|_| "bad mac".to_owned())?;
        Some(m)
    } else {
        None
    };
    Ok(DecodedPairMsg {
        spake_msg,
        pubkey,
        sig,
        name,
        mac,
    })
}

fn pair_sig_message(spake_msg: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(14 + spake_msg.len());
    m.extend_from_slice(b"blip-pair-v1:");
    m.extend_from_slice(spake_msg);
    m
}

fn noise_auth_message(noise_static_pub: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(15 + noise_static_pub.len());
    m.extend_from_slice(b"blip-noise-v1:");
    m.extend_from_slice(noise_static_pub);
    m
}

fn verify_peer_identity_proof(
    pubkey: &[u8; 32],
    sig_bytes: &[u8; 64],
    signed_msg: &[u8],
) -> Result<String, String> {
    let vk =
        VerifyingKey::from_bytes(pubkey).map_err(|e| format!("invalid peer ed25519 key: {e}"))?;
    let sig = Signature::from_bytes(sig_bytes);
    vk.verify_strict(signed_msg, &sig)
        .map_err(|e| format!("peer ed25519 signature failed: {e}"))?;
    Ok(peer_id_from_pubkey(pubkey))
}

async fn write_noise_chunked(
    stream: &mut TcpStream,
    transport: &mut TransportState,
    payload: &[u8],
) -> Result<(), String> {
    let mut cipher_buf = vec![0u8; NOISE_BUF_BYTES];
    let mut chunk_buf = Vec::with_capacity(NOISE_MAX_CHUNK_BYTES + 1);
    let total = payload.len();
    let mut offset = 0;

    loop {
        let end = (offset + NOISE_MAX_CHUNK_BYTES).min(total);
        let is_final = end == total;
        chunk_buf.clear();
        chunk_buf.push(if is_final { 0x01 } else { 0x00 });
        chunk_buf.extend_from_slice(&payload[offset..end]);
        let n = transport
            .write_message(&chunk_buf, &mut cipher_buf)
            .map_err(|e| format!("noise encrypt failed: {e}"))?;
        write_frame(stream, &cipher_buf[..n]).await?;
        offset = end;
        if is_final {
            break;
        }
    }
    Ok(())
}

async fn read_noise_chunked_with_frame_timeout(
    stream: &mut TcpStream,
    transport: &mut TransportState,
    max_total_bytes: usize,
    enforce_per_frame_io_timeout: bool,
) -> Result<Vec<u8>, String> {
    let mut plain_buf = vec![0u8; NOISE_BUF_BYTES];
    let mut out = Vec::new();
    loop {
        let frame = if enforce_per_frame_io_timeout {
            read_frame(stream, NOISE_BUF_BYTES).await?
        } else {
            read_frame_raw(stream, NOISE_BUF_BYTES).await?
        };
        let n = transport
            .read_message(&frame, &mut plain_buf)
            .map_err(|e| format!("noise decrypt failed: {e}"))?;
        if n == 0 {
            return Err("empty noise chunk".to_owned());
        }
        let is_final = plain_buf[0] == 0x01;
        let chunk = &plain_buf[1..n];
        if out.len() + chunk.len() > max_total_bytes {
            return Err("reassembled payload exceeds max limit".to_owned());
        }
        out.extend_from_slice(chunk);
        if is_final {
            break;
        }
    }
    Ok(out)
}

async fn read_noise_chunked(
    stream: &mut TcpStream,
    transport: &mut TransportState,
    max_total_bytes: usize,
) -> Result<Vec<u8>, String> {
    read_noise_chunked_with_frame_timeout(stream, transport, max_total_bytes, true).await
}

fn build_noise_auth_proof(local_identity: &SigningKey, noise_static_pub: &[u8]) -> Vec<u8> {
    let local_pub = local_identity.verifying_key().to_bytes();
    let sig = local_identity
        .sign(&noise_auth_message(noise_static_pub))
        .to_bytes();
    let mut auth_payload = Vec::with_capacity(96);
    auth_payload.extend_from_slice(&local_pub);
    auth_payload.extend_from_slice(&sig);
    auth_payload
}

fn verify_noise_auth_proof(
    peer_auth: &[u8],
    remote_noise_static: &[u8],
    store: &Arc<Mutex<ClipboardStore>>,
) -> Result<String, String> {
    if peer_auth.len() != 96 {
        return Err("invalid peer auth frame".to_owned());
    }
    let peer_pub: [u8; 32] = peer_auth[0..32].try_into().map_err(|_| "bad pk")?;
    let peer_sig: [u8; 64] = peer_auth[32..96].try_into().map_err(|_| "bad sig")?;
    let peer_id = verify_peer_identity_proof(
        &peer_pub,
        &peer_sig,
        &noise_auth_message(remote_noise_static),
    )?;
    let guard = store.lock().unwrap_or_else(|e| e.into_inner());
    if guard.get_trusted_peer_key(&peer_id)? != Some(peer_pub) {
        return Err("untrusted remote peer".to_owned());
    }
    let peer_name = guard
        .get_trusted_peer_name(&peer_id)?
        .map(|n| crate::db::format_short_device_label(&n))
        .unwrap_or_else(|| "LAN".to_owned());
    Ok(peer_name)
}

/// Initiates SPAKE2 PIN pairing (`MODE_PAIR`) against `addr` and persists the verified peer
/// within a strict single `IO_TIMEOUT` (`5s`) bound.
pub async fn pair_with_peer_addr(
    addr: SocketAddr,
    pin: &str,
    local_identity: &SigningKey,
    local_name: &str,
    store: &Arc<Mutex<ClipboardStore>>,
) -> Result<String, String> {
    tokio::time::timeout(IO_TIMEOUT, async {
        let mut stream = TcpStream::connect(addr)
            .await
            .map_err(|e| format!("connect failed: {e}"))?;

        write_frame(&mut stream, &[MODE_PAIR]).await?;

        let (spake_state, msg_a) = Spake2::<Ed25519Group>::start_a(
            &Password::new(pin.as_bytes()),
            &Identity::new(SPAKE_ID_INITIATOR),
            &Identity::new(SPAKE_ID_RESPONDER),
        );

        let local_pub = local_identity.verifying_key().to_bytes();
        let sig_a = local_identity.sign(&pair_sig_message(&msg_a)).to_bytes();
        let frame_a = encode_pair_msg(&msg_a, &local_pub, &sig_a, local_name, None);
        write_frame(&mut stream, &frame_a).await?;

        let frame_b = read_frame(&mut stream, 4096).await?;
        let dec_b = decode_pair_msg(&frame_b, true)?;
        let peer_id = verify_peer_identity_proof(
            &dec_b.pubkey,
            &dec_b.sig,
            &pair_sig_message(dec_b.spake_msg),
        )?;

        let shared_key = spake_state
            .finish(dec_b.spake_msg)
            .map_err(|e| format!("SPAKE2 finish failed: {e:?}"))?;
        let expected_mac_b = compute_pair_mac(&shared_key, b"b", &dec_b.pubkey, &dec_b.name);
        if dec_b.mac != Some(expected_mac_b) {
            return Err("pairing PIN verification failed".to_owned());
        }

        let mac_a = compute_pair_mac(&shared_key, b"a", &local_pub, local_name);
        write_frame(&mut stream, &mac_a).await?;

        store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upsert_trusted_peer(&peer_id, &dec_b.name, &dec_b.pubkey, now_epoch_ms())?;
        Ok(dec_b.name)
    })
    .await
    .map_err(|_| "pairing timed out".to_owned())?
}

/// Sends a single clipboard payload to `addr` over `Noise_XX` with mutual `ed25519` authentication.
pub async fn send_clipboard_entry_noise(
    addr: SocketAddr,
    local_identity: &SigningKey,
    store: &Arc<Mutex<ClipboardStore>>,
    content: &str,
) -> Result<(), String> {
    if content.is_empty() || content.len() > MAX_ENTRY_BYTES {
        return Ok(());
    }
    let mut stream = tokio::time::timeout(IO_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| "connect timed out".to_owned())?
        .map_err(|e| format!("connect failed: {e}"))?;

    write_frame(&mut stream, &[MODE_SYNC]).await?;

    let builder = Builder::new(NOISE_PATTERN.parse().map_err(|e| format!("{e}"))?);
    let keypair = builder
        .generate_keypair()
        .map_err(|e| format!("noise keygen failed: {e}"))?;
    let mut hs = builder
        .local_private_key(&keypair.private)
        .build_initiator()
        .map_err(|e| format!("noise initiator failed: {e}"))?;

    let mut buf = vec![0u8; NOISE_BUF_BYTES];
    // -> e
    let n = hs
        .write_message(&[], &mut buf)
        .map_err(|e| format!("noise msg1 failed: {e}"))?;
    write_frame(&mut stream, &buf[..n]).await?;

    // <- e, ee, s, es
    let msg2 = read_frame(&mut stream, NOISE_BUF_BYTES).await?;
    let _ = hs
        .read_message(&msg2, &mut buf)
        .map_err(|e| format!("noise msg2 failed: {e}"))?;

    // -> s, se
    let n = hs
        .write_message(&[], &mut buf)
        .map_err(|e| format!("noise msg3 failed: {e}"))?;
    write_frame(&mut stream, &buf[..n]).await?;

    let remote_static = hs
        .get_remote_static()
        .ok_or_else(|| "missing remote noise static key".to_owned())?
        .to_vec();
    let mut transport = hs
        .into_transport_mode()
        .map_err(|e| format!("noise transport transition failed: {e}"))?;

    // Exchange and verify ed25519 identity proofs bound to Noise static keys.
    let auth_payload = build_noise_auth_proof(local_identity, &keypair.public);
    write_noise_chunked(&mut stream, &mut transport, &auth_payload).await?;

    let peer_auth = read_noise_chunked(&mut stream, &mut transport, 256).await?;
    verify_noise_auth_proof(&peer_auth, &remote_static, store)?;

    write_noise_chunked(&mut stream, &mut transport, content.as_bytes()).await?;
    Ok(())
}

struct InboundContext<'a> {
    local_identity: &'a SigningKey,
    local_name: &'a str,
    pairing: &'a PairingCoordinator,
    store: &'a Arc<Mutex<ClipboardStore>>,
    remote_dirty: &'a AtomicBool,
    on_remote_insert: Option<&'a Arc<dyn Fn() + Send + Sync>>,
}

/// Handles an inbound TCP connection (`MODE_PAIR` or `MODE_SYNC`) with a 60s
/// sleep-resilient stream read timeout.
pub async fn handle_inbound_connection(
    stream: TcpStream,
    local_identity: &SigningKey,
    local_name: &str,
    pairing: &PairingCoordinator,
    store: &Arc<Mutex<ClipboardStore>>,
    remote_dirty: &AtomicBool,
    on_remote_insert: Option<&Arc<dyn Fn() + Send + Sync>>,
) -> Result<(), String> {
    let ctx = InboundContext {
        local_identity,
        local_name,
        pairing,
        store,
        remote_dirty,
        on_remote_insert,
    };
    handle_inbound_connection_with_timeout(stream, &ctx, STREAM_IDLE_TIMEOUT).await
}

async fn handle_inbound_connection_with_timeout(
    mut stream: TcpStream,
    ctx: &InboundContext<'_>,
    stream_read_timeout: Duration,
) -> Result<(), String> {
    let local_identity = ctx.local_identity;
    let local_name = ctx.local_name;
    let pairing = ctx.pairing;
    let store = ctx.store;
    let remote_dirty = ctx.remote_dirty;
    let on_remote_insert = ctx.on_remote_insert;
    let mode_frame = read_frame(&mut stream, 16).await?;
    match mode_frame.first().copied() {
        Some(MODE_PAIR) => {
            let Some(pin) = pairing.current_pin_if_active() else {
                return Err("pairing window is closed".to_owned());
            };
            let frame_a = read_frame(&mut stream, 4096).await?;
            let dec_a = decode_pair_msg(&frame_a, false)?;
            let peer_id = verify_peer_identity_proof(
                &dec_a.pubkey,
                &dec_a.sig,
                &pair_sig_message(dec_a.spake_msg),
            )?;

            let (spake_state, msg_b) = Spake2::<Ed25519Group>::start_b(
                &Password::new(pin.as_bytes()),
                &Identity::new(SPAKE_ID_INITIATOR),
                &Identity::new(SPAKE_ID_RESPONDER),
            );
            let shared_key = match spake_state.finish(dec_a.spake_msg) {
                Ok(k) => k,
                Err(e) => {
                    pairing.record_failure();
                    return Err(format!("SPAKE2 responder finish failed: {e:?}"));
                }
            };

            let local_pub = local_identity.verifying_key().to_bytes();
            let sig_b = local_identity.sign(&pair_sig_message(&msg_b)).to_bytes();
            let mac_b = compute_pair_mac(&shared_key, b"b", &local_pub, local_name);
            let frame_b = encode_pair_msg(&msg_b, &local_pub, &sig_b, local_name, Some(&mac_b));
            write_frame(&mut stream, &frame_b).await?;

            let mac_a = match read_frame(&mut stream, 64).await {
                Ok(m) => m,
                Err(e) => {
                    pairing.record_failure();
                    return Err(e);
                }
            };
            let expected_mac_a = compute_pair_mac(&shared_key, b"a", &dec_a.pubkey, &dec_a.name);
            if mac_a.as_slice() != expected_mac_a {
                pairing.record_failure();
                return Err("initiator pairing MAC mismatch".to_owned());
            }

            store
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .upsert_trusted_peer(&peer_id, &dec_a.name, &dec_a.pubkey, now_epoch_ms())?;
            pairing.close();
            Ok(())
        }
        Some(MODE_SYNC) => {
            let builder = Builder::new(NOISE_PATTERN.parse().map_err(|e| format!("{e}"))?);
            let keypair = builder
                .generate_keypair()
                .map_err(|e| format!("noise keygen failed: {e}"))?;
            let mut hs = builder
                .local_private_key(&keypair.private)
                .build_responder()
                .map_err(|e| format!("noise responder failed: {e}"))?;

            let mut buf = vec![0u8; NOISE_BUF_BYTES];
            // <- e
            let msg1 = read_frame(&mut stream, NOISE_BUF_BYTES).await?;
            let _ = hs
                .read_message(&msg1, &mut buf)
                .map_err(|e| format!("noise msg1 failed: {e}"))?;

            // -> e, ee, s, es
            let n = hs
                .write_message(&[], &mut buf)
                .map_err(|e| format!("noise msg2 failed: {e}"))?;
            write_frame(&mut stream, &buf[..n]).await?;

            // <- s, se
            let msg3 = read_frame(&mut stream, NOISE_BUF_BYTES).await?;
            let _ = hs
                .read_message(&msg3, &mut buf)
                .map_err(|e| format!("noise msg3 failed: {e}"))?;

            let remote_static = hs
                .get_remote_static()
                .ok_or_else(|| "missing initiator noise static key".to_owned())?
                .to_vec();
            let mut transport = hs
                .into_transport_mode()
                .map_err(|e| format!("noise transport transition failed: {e}"))?;

            let peer_auth = read_noise_chunked(&mut stream, &mut transport, 256).await?;
            let peer_device = verify_noise_auth_proof(&peer_auth, &remote_static, store)?;

            let auth_payload = build_noise_auth_proof(local_identity, &keypair.public);
            write_noise_chunked(&mut stream, &mut transport, &auth_payload).await?;

            loop {
                let raw_payload = match tokio::time::timeout(
                    stream_read_timeout,
                    read_noise_chunked_with_frame_timeout(
                        &mut stream,
                        &mut transport,
                        MAX_ENTRY_BYTES,
                        false,
                    ),
                )
                .await
                {
                    Ok(Ok(payload)) => payload,
                    Ok(Err(_)) => break,
                    Err(_) => {
                        eprintln!(
                            "blip-sync: Noise_XX stream read timed out after {}s; dropping dead socket",
                            stream_read_timeout.as_secs()
                        );
                        break;
                    }
                };

                let text = String::from_utf8(raw_payload)
                    .map_err(|_| "remote payload is not valid UTF-8".to_owned())?;
                if text.is_empty() || text.len() > MAX_ENTRY_BYTES {
                    continue;
                }

                let inserted = {
                    let guard = store.lock().unwrap_or_else(|e| e.into_inner());
                    // Top-of-stack hash deduplication: ignore if matches current top entry.
                    if guard.top_hash()? == Some(hash_content(&text)) {
                        continue;
                    }
                    // Persist with EntryOrigin::Remote and source_device (never re-broadcast).
                    guard.insert_entry_from(
                        &text,
                        now_epoch_ms(),
                        EntryOrigin::Remote,
                        Some(&peer_device),
                    )?
                };
                if inserted == InsertOutcome::Inserted {
                    remote_dirty.store(true, Ordering::Release);
                    if let Some(cb) = on_remote_insert {
                        cb();
                    }
                }
            }
            Ok(())
        }
        _ => Err("unknown wire mode".to_owned()),
    }
}

#[derive(Clone)]
pub struct SyncHandle {
    local_tx: mpsc::Sender<String>,
    cmd_tx: mpsc::Sender<SyncCommand>,
    pairing: Arc<PairingCoordinator>,
    discovered: Arc<Mutex<HashMap<String, DiscoveredPeer>>>,
    remote_dirty: Arc<AtomicBool>,
    pending_status: Arc<Mutex<Option<String>>>,
    local_peer_id: String,
    local_name: String,
}

enum SyncCommand {
    StartPairingMode,
    PairingSucceeded,
    PairTarget { target: String, pin: String },
    Shutdown,
}

impl SyncHandle {
    pub fn notify_local_copy(&self, text: String) {
        let _ = self.local_tx.try_send(text);
    }

    pub fn open_pairing_window(&self) -> (String, String) {
        let pin = self.pairing.open_with_random_pin();
        let _ = self.cmd_tx.try_send(SyncCommand::StartPairingMode);
        (self.local_name.clone(), pin)
    }

    /// Dispatches asynchronous SPAKE2 pairing without blocking the UI thread.
    pub fn start_pair_with_target(&self, target: String, pin: String) -> Result<(), String> {
        self.cmd_tx
            .try_send(SyncCommand::PairTarget { target, pin })
            .map_err(|_| "sync service busy".to_owned())
    }

    pub fn take_status_message(&self) -> Option<String> {
        self.pending_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub fn discovered_peers(&self) -> Vec<DiscoveredPeer> {
        self.discovered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    pub fn take_remote_dirty(&self) -> bool {
        self.remote_dirty.swap(false, Ordering::AcqRel)
    }

    pub fn local_peer_id(&self) -> &str {
        &self.local_peer_id
    }
}

pub struct SyncGuard {
    handle: SyncHandle,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

struct SyncActorConfig {
    db_path: PathBuf,
    identity: SigningKey,
    local_peer_id: String,
    local_name: String,
    pairing: Arc<PairingCoordinator>,
    discovered: Arc<Mutex<HashMap<String, DiscoveredPeer>>>,
    remote_dirty: Arc<AtomicBool>,
    pending_status: Arc<Mutex<Option<String>>>,
    on_ui_wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl SyncGuard {
    pub fn start(
        db_path: PathBuf,
        on_ui_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, String> {
        let store = ClipboardStore::open(&db_path)?;
        let identity = load_or_create_identity(&store)?;
        drop(store);

        let local_peer_id = peer_id_from_pubkey(&identity.verifying_key().to_bytes());
        let local_name = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| format!("blip-{}", &local_peer_id[..6]));

        let (local_tx, local_rx) = mpsc::channel(OUTBOUND_QUEUE_CAPACITY);
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let pairing = Arc::new(PairingCoordinator::new());
        let discovered = Arc::new(Mutex::new(HashMap::new()));
        let remote_dirty = Arc::new(AtomicBool::new(false));
        let pending_status = Arc::new(Mutex::new(None));

        let handle = SyncHandle {
            local_tx,
            cmd_tx,
            pairing: Arc::clone(&pairing),
            discovered: Arc::clone(&discovered),
            remote_dirty: Arc::clone(&remote_dirty),
            pending_status: Arc::clone(&pending_status),
            local_peer_id: local_peer_id.clone(),
            local_name: local_name.clone(),
        };

        let cfg = SyncActorConfig {
            db_path,
            identity,
            local_peer_id,
            local_name,
            pairing,
            discovered,
            remote_dirty,
            pending_status,
            on_ui_wake,
        };

        let cmd_tx_for_actor = handle.cmd_tx.clone();
        let join_handle = std::thread::Builder::new()
            .name("blip-sync".to_owned())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                rt.block_on(run_sync_actor(cfg, local_rx, cmd_rx, cmd_tx_for_actor));
            })
            .map_err(|e| format!("failed to spawn blip-sync thread: {e}"))?;

        Ok(Self {
            handle,
            join_handle: Some(join_handle),
        })
    }

    pub fn handle(&self) -> SyncHandle {
        self.handle.clone()
    }
}

impl Drop for SyncGuard {
    fn drop(&mut self) {
        let _ = self.handle.cmd_tx.try_send(SyncCommand::Shutdown);
        if let Some(h) = self.join_handle.take() {
            let _ = h.join();
        }
    }
}

struct ActiveDiscovery {
    mdns: Option<ServiceDaemon>,
    mdns_browse_task: Option<tokio::task::JoinHandle<()>>,
    udp_beacon_task: tokio::task::JoinHandle<()>,
}

impl ActiveDiscovery {
    fn start(cfg: &SyncActorConfig, tcp_port: u16) -> Self {
        let mdns = ServiceDaemon::new().ok();
        let mut mdns_browse_task = None;
        if let Some(ref daemon) = mdns {
            let host = format!("{}.local.", cfg.local_peer_id);
            let props = [
                ("peer_id", cfg.local_peer_id.as_str()),
                ("name", cfg.local_name.as_str()),
            ];
            if let Ok(info) = ServiceInfo::new(
                MDNS_SERVICE_TYPE,
                &cfg.local_peer_id,
                &host,
                "",
                tcp_port,
                &props[..],
            ) {
                let _ = daemon.register(info.enable_addr_auto());
            }
            if let Ok(browse_rx) = daemon.browse(MDNS_SERVICE_TYPE) {
                let discovered_mdns = Arc::clone(&cfg.discovered);
                let self_id = cfg.local_peer_id.clone();
                mdns_browse_task = Some(tokio::spawn(async move {
                    while let Ok(event) = browse_rx.recv_async().await {
                        match event {
                            ServiceEvent::ServiceResolved(info) => {
                                let peer_id = info
                                    .get_property_val_str("peer_id")
                                    .unwrap_or("")
                                    .to_owned();
                                if peer_id.is_empty() || peer_id == self_id {
                                    continue;
                                }
                                let name = info
                                    .get_property_val_str("name")
                                    .unwrap_or(&peer_id)
                                    .to_owned();
                                if let Some(ip) = info.get_addresses_v4().into_iter().next() {
                                    let addr =
                                        SocketAddr::new(std::net::IpAddr::V4(ip), info.get_port());
                                    discovered_mdns
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .insert(
                                            peer_id.clone(),
                                            DiscoveredPeer {
                                                peer_id,
                                                display_name: name,
                                                addr,
                                            },
                                        );
                                }
                            }
                            ServiceEvent::ServiceRemoved(_, fullname) => {
                                let mut guard =
                                    discovered_mdns.lock().unwrap_or_else(|e| e.into_inner());
                                guard.retain(|pid, _| !fullname.starts_with(pid));
                            }
                            _ => {}
                        }
                    }
                }));
            }
        }

        let local_peer_id = peer_id_from_pubkey(&cfg.identity.verifying_key().to_bytes());
        let udp_beacon_task = spawn_udp_beacon_task(
            local_peer_id,
            cfg.local_name.clone(),
            tcp_port,
            Arc::clone(&cfg.discovered),
            cfg.db_path.clone(),
            cfg.identity.clone(),
            Arc::clone(&cfg.pending_status),
            cfg.on_ui_wake.clone(),
        );

        Self {
            mdns,
            mdns_browse_task,
            udp_beacon_task,
        }
    }

    fn shutdown(self) {
        self.udp_beacon_task.abort();
        if let Some(task) = self.mdns_browse_task {
            task.abort();
        }
        if let Some(daemon) = self.mdns {
            let _ = daemon.shutdown();
        }
    }
}

async fn run_sync_actor(
    cfg: SyncActorConfig,
    mut local_rx: mpsc::Receiver<String>,
    mut cmd_rx: mpsc::Receiver<SyncCommand>,
    cmd_tx: mpsc::Sender<SyncCommand>,
) {
    let Ok(listener) = TcpListener::bind("0.0.0.0:0").await else {
        return;
    };
    let tcp_port = listener.local_addr().map(|a| a.port()).unwrap_or(0);

    let mut active_discovery: Option<ActiveDiscovery> = None;
    let mut pairing_deadline: Option<tokio::time::Instant> = None;
    const PAIRING_INACTIVITY_TIMEOUT: Duration = Duration::from_secs(60);
    const RETRY_DELAYS: [Duration; 3] = [
        Duration::from_secs(5),
        Duration::from_secs(30),
        Duration::from_secs(120),
    ];

    loop {
        tokio::select! {
            accept_res = listener.accept() => {
                if let Ok((stream, _)) = accept_res {
                    let db_p = cfg.db_path.clone();
                    let id_c = cfg.identity.clone();
                    let name_c = cfg.local_name.clone();
                    let pair_c = Arc::clone(&cfg.pairing);
                    let dirty_c = Arc::clone(&cfg.remote_dirty);
                    let cb_c = cfg.on_ui_wake.clone();
                    let cmd_tx_c = cmd_tx.clone();
                    tokio::spawn(async move {
                        let Ok(store) = ClipboardStore::open(&db_p) else { return; };
                        let store_arc = Arc::new(Mutex::new(store));
                        let was_pairing = pair_c.current_pin_if_active().is_some();
                        if handle_inbound_connection(
                            stream,
                            &id_c,
                            &name_c,
                            &pair_c,
                            &store_arc,
                            &dirty_c,
                            cb_c.as_ref(),
                        ).await.is_ok() && was_pairing && pair_c.current_pin_if_active().is_none() {
                            let _ = cmd_tx_c.try_send(SyncCommand::PairingSucceeded);
                        }
                    });
                }
            }
            Some(text) = local_rx.recv() => {
                let peers: Vec<DiscoveredPeer> = cfg
                    .discovered
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .values()
                    .cloned()
                    .collect();
                for peer in peers {
                    let db_p = cfg.db_path.clone();
                    let id_c = cfg.identity.clone();
                    let payload = text.clone();
                    tokio::spawn(async move {
                        let Ok(store) = ClipboardStore::open(&db_p) else { return; };
                        let is_trusted = store.get_trusted_peer_key(&peer.peer_id).ok().flatten().is_some();
                        if is_trusted {
                            let store_arc = Arc::new(Mutex::new(store));
                            if send_clipboard_entry_noise(peer.addr, &id_c, &store_arc, &payload)
                                .await
                                .is_err()
                            {
                                for delay in RETRY_DELAYS {
                                    tokio::time::sleep(delay).await;
                                    if send_clipboard_entry_noise(peer.addr, &id_c, &store_arc, &payload)
                                        .await
                                        .is_ok()
                                    {
                                        break;
                                    }
                                }
                            }
                        }
                    });
                }
            }
            _ = async {
                match pairing_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                if let Some(disc) = active_discovery.take() {
                    disc.shutdown();
                }
                pairing_deadline = None;
            }
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    SyncCommand::StartPairingMode => {
                        if active_discovery.is_none() {
                            active_discovery = Some(ActiveDiscovery::start(&cfg, tcp_port));
                        }
                        pairing_deadline = Some(tokio::time::Instant::now() + PAIRING_INACTIVITY_TIMEOUT);
                    }
                    SyncCommand::PairingSucceeded => {
                        if let Some(disc) = active_discovery.take() {
                            disc.shutdown();
                        }
                        pairing_deadline = None;
                    }
                    SyncCommand::PairTarget { target, pin } => {
                        if active_discovery.is_none() {
                            active_discovery = Some(ActiveDiscovery::start(&cfg, tcp_port));
                        }
                        pairing_deadline = Some(tokio::time::Instant::now() + PAIRING_INACTIVITY_TIMEOUT);
                        let resolved_addr = resolve_pair_target(&target, &cfg.discovered);
                        let db_p = cfg.db_path.clone();
                        let id_c = cfg.identity.clone();
                        let name_c = cfg.local_name.clone();
                        let status_c = Arc::clone(&cfg.pending_status);
                        let wake_c = cfg.on_ui_wake.clone();
                        let cmd_tx_c = cmd_tx.clone();
                        tokio::spawn(async move {
                            let msg = match resolved_addr {
                                Some(addr) => {
                                    #[cfg(target_os = "macos")]
                                    send_udp_connect_request(addr.ip(), tcp_port, &pin).await;
                                    match ClipboardStore::open(&db_p) {
                                        Ok(store) => {
                                            let store_arc = Arc::new(Mutex::new(store));
                                            match pair_with_peer_addr(addr, &pin, &id_c, &name_c, &store_arc).await {
                                                Ok(peer_name) => {
                                                    let _ = cmd_tx_c.try_send(SyncCommand::PairingSucceeded);
                                                    format!("Paired with '{peer_name}'")
                                                }
                                                Err(err) => format!("Pairing failed: {err}"),
                                            }
                                        }
                                        Err(e) => format!("Pairing failed: {e}"),
                                    }
                                }
                                None => format!("Peer '{target}' not found on LAN (use ip:port or discovered name)"),
                            };
                            *status_c.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                            if let Some(cb) = wake_c {
                                cb();
                            }
                        });
                    }
                    SyncCommand::Shutdown => break,
                }
            }
        }
    }

    if let Some(disc) = active_discovery.take() {
        disc.shutdown();
    }
}

fn resolve_pair_target(
    target: &str,
    discovered: &Mutex<HashMap<String, DiscoveredPeer>>,
) -> Option<SocketAddr> {
    if let Ok(addr) = target.parse::<SocketAddr>() {
        return Some(addr);
    }
    let guard = discovered.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .values()
        .find(|p| {
            p.display_name.eq_ignore_ascii_case(target)
                || p.peer_id.eq_ignore_ascii_case(target)
                || p.addr.ip().to_string() == target
        })
        .map(|p| p.addr)
}

const UDP_BEACON_PORT: u16 = 4243;

#[cfg(target_os = "macos")]
async fn send_udp_connect_request(peer_ip: std::net::IpAddr, local_tcp_port: u16, pin: &str) {
    if let Ok(sock) = tokio::net::UdpSocket::bind("0.0.0.0:0").await {
        let payload = format!("CONNECT_REQ|{local_tcp_port}|{}", pin.replace('|', ""));
        let _ = sock
            .send_to(
                payload.as_bytes(),
                SocketAddr::new(peer_ip, UDP_BEACON_PORT),
            )
            .await;
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_udp_beacon_task(
    local_id: String,
    local_name: String,
    tcp_port: u16,
    discovered: Arc<Mutex<HashMap<String, DiscoveredPeer>>>,
    db_path: PathBuf,
    identity: SigningKey,
    pending_status: Arc<Mutex<Option<String>>>,
    on_ui_wake: Option<Arc<dyn Fn() + Send + Sync>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Ok(std_sock) = std::net::UdpSocket::bind(("0.0.0.0", UDP_BEACON_PORT)) else {
            return;
        };
        let _ = std_sock.set_broadcast(true);
        let _ = std_sock.set_nonblocking(true);
        let Ok(sock) = tokio::net::UdpSocket::from_std(std_sock) else {
            return;
        };

        let beacon = format!(
            "BEACON|{}|{}|{tcp_port}",
            local_id,
            local_name.replace('|', "")
        );
        let beacon_ack = format!(
            "BEACON_ACK|{}|{}|{tcp_port}",
            local_id,
            local_name.replace('|', "")
        );
        let mut buf = [0u8; 512];
        let mut tick = tokio::time::interval(Duration::from_millis(1500));
        let mut empty_probes: u32 = 0;

        loop {
            tokio::select! {
                _ = tick.tick() => {
                    let has_peers = !discovered.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
                    if has_peers {
                        empty_probes = 0;
                    } else {
                        empty_probes = empty_probes.saturating_add(1);
                        // After 20 active probes (30s) with no peers, back off to ~6s cadence.
                        if empty_probes > 20 && !empty_probes.is_multiple_of(4) {
                            continue;
                        }
                    }
                    let _ = sock.send_to(beacon.as_bytes(), ("255.255.255.255", UDP_BEACON_PORT)).await;
                }
                recv_res = sock.recv_from(&mut buf) => {
                    let Ok((n, src)) = recv_res else { continue; };
                    let Ok(text) = std::str::from_utf8(&buf[..n]) else { continue; };
                    let mut parts = text.split('|');
                    let kind = parts.next().unwrap_or("");
                    if kind == "BEACON" || kind == "BEACON_ACK" {
                        let Some(pid) = parts.next().filter(|s| !s.is_empty() && *s != local_id) else {
                            continue;
                        };
                        let Some(name) = parts.next() else { continue; };
                        let Some(port) = parts.next().and_then(|s| s.trim().parse::<u16>().ok()).filter(|&p| p > 0) else {
                            continue;
                        };
                        let peer_addr = SocketAddr::new(src.ip(), port);
                        let is_new = {
                            let mut guard = discovered.lock().unwrap_or_else(|e| e.into_inner());
                            let changed = guard
                                .get(pid)
                                .is_none_or(|p| p.addr != peer_addr || p.display_name != name);
                            if changed {
                                guard.insert(pid.to_owned(), DiscoveredPeer {
                                    peer_id: pid.to_owned(),
                                    display_name: name.to_owned(),
                                    addr: peer_addr,
                                });
                            }
                            changed
                        };
                        if is_new {
                            empty_probes = 0;
                        }
                        // Stateful firewall pinhole reply only on BEACON (never on BEACON_ACK) to prevent ping-pong storms.
                        if kind == "BEACON" {
                            let _ = sock.send_to(beacon_ack.as_bytes(), src).await;
                        }
                        if is_new {
                            if let Some(ref wake) = on_ui_wake {
                                wake();
                            }
                        }
                    } else if kind == "CONNECT_REQ" {
                        let Some(port) = parts.next().and_then(|s| s.trim().parse::<u16>().ok()).filter(|&p| p > 0) else {
                            continue;
                        };
                        let Some(pin) = parts.next().map(|s| s.trim().to_owned()) else {
                            continue;
                        };
                        let target_addr = SocketAddr::new(src.ip(), port);
                        let db_p = db_path.clone();
                        let id_c = identity.clone();
                        let name_c = local_name.clone();
                        let status_c = Arc::clone(&pending_status);
                        let wake_c = on_ui_wake.clone();
                        tokio::spawn(async move {
                            if let Ok(store) = ClipboardStore::open(&db_p) {
                                let store_arc = Arc::new(Mutex::new(store));
                                let msg = match pair_with_peer_addr(target_addr, &pin, &id_c, &name_c, &store_arc).await {
                                    Ok(peer_name) => format!("Paired with '{peer_name}'"),
                                    Err(err) => format!("Pairing failed: {err}"),
                                };
                                *status_c.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                                if let Some(ref wake) = wake_c {
                                    wake();
                                }
                            }
                        });
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_command_parser_respects_boundaries_and_arguments() {
        assert_eq!(
            parse_slash_command("/pair"),
            Some(SlashCommand::OpenPairingWindow)
        );
        assert_eq!(
            parse_slash_command("  /pair 192.168.1.42:9000 123456 "),
            Some(SlashCommand::PairWithPeer {
                target: "192.168.1.42:9000".to_owned(),
                pin: "123456".to_owned(),
            })
        );
        assert_eq!(parse_slash_command("/peers"), Some(SlashCommand::ListPeers));
        assert_eq!(parse_slash_command("/pairings"), None);
        assert_eq!(parse_slash_command("normal search"), None);
    }

    #[tokio::test]
    async fn spake2_pairing_and_noise_xx_sync_with_large_chunking_and_dedup() {
        let store_a = Arc::new(Mutex::new(ClipboardStore::open_in_memory().unwrap()));
        let store_b_arc = Arc::new(Mutex::new(ClipboardStore::open_in_memory().unwrap()));
        let id_a = {
            let g = store_a.lock().unwrap();
            load_or_create_identity(&g).unwrap()
        };
        let id_b = {
            let g = store_b_arc.lock().unwrap();
            load_or_create_identity(&g).unwrap()
        };

        let pairing_b = Arc::new(PairingCoordinator::new());
        pairing_b.open_with_pin("424242".to_owned());
        let dirty_b = Arc::new(AtomicBool::new(false));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_b = listener.local_addr().unwrap();

        let id_b_srv = id_b.clone();
        let pairing_srv = Arc::clone(&pairing_b);
        let dirty_srv = Arc::clone(&dirty_b);
        let store_b_srv = Arc::clone(&store_b_arc);

        // Wrong PIN must fail and NOT persist peer.
        let accept_task_1 = tokio::spawn({
            let id_b = id_b_srv.clone();
            let pairing = Arc::clone(&pairing_srv);
            let dirty = Arc::clone(&dirty_srv);
            let store_b = Arc::clone(&store_b_srv);
            async move {
                let (stream, _) = listener.accept().await.unwrap();
                let _ = handle_inbound_connection(
                    stream, &id_b, "PeerB", &pairing, &store_b, &dirty, None,
                )
                .await;
                listener
            }
        });

        let bad_pair = pair_with_peer_addr(addr_b, "000000", &id_a, "PeerA", &store_a).await;
        assert!(bad_pair.is_err());
        let listener = accept_task_1.await.unwrap();
        assert!(store_a
            .lock()
            .unwrap()
            .list_trusted_peers()
            .unwrap()
            .is_empty());

        // Correct PIN must succeed and mutually trust ed25519 keys.
        let accept_task_2 = tokio::spawn({
            let id_b = id_b_srv.clone();
            let pairing = Arc::clone(&pairing_srv);
            let dirty = Arc::clone(&dirty_srv);
            let store_b = Arc::clone(&store_b_srv);
            async move {
                let (stream, _) = listener.accept().await.unwrap();
                handle_inbound_connection(stream, &id_b, "PeerB", &pairing, &store_b, &dirty, None)
                    .await
                    .unwrap();
                listener
            }
        });

        let paired_name = pair_with_peer_addr(addr_b, "424242", &id_a, "PeerA", &store_a)
            .await
            .unwrap();
        assert_eq!(paired_name, "PeerB");
        let listener = accept_task_2.await.unwrap();
        assert_eq!(
            store_a.lock().unwrap().list_trusted_peers().unwrap().len(),
            1
        );
        assert_eq!(
            store_b_arc
                .lock()
                .unwrap()
                .list_trusted_peers()
                .unwrap()
                .len(),
            1
        );

        // Noise_XX sync of a 150KB payload (> 65,535-byte single Noise message limit).
        let big_payload = "blip-chunk-".repeat(14_000);
        assert!(big_payload.len() > 65_535);

        let accept_task_3 = tokio::spawn({
            let id_b = id_b_srv.clone();
            let pairing = Arc::clone(&pairing_srv);
            let dirty = Arc::clone(&dirty_srv);
            let store_b = Arc::clone(&store_b_srv);
            async move {
                let (stream, _) = listener.accept().await.unwrap();
                handle_inbound_connection(stream, &id_b, "PeerB", &pairing, &store_b, &dirty, None)
                    .await
                    .unwrap();
                listener
            }
        });

        send_clipboard_entry_noise(addr_b, &id_a, &store_a, &big_payload)
            .await
            .unwrap();
        let listener = accept_task_3.await.unwrap();

        let entries = store_b_arc.lock().unwrap().list_recent(10).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].content, big_payload);
        assert_eq!(entries[0].origin, "remote");
        assert!(dirty_b.load(Ordering::Acquire));

        // Duplicate top-of-stack hash must be ignored without bumping/dirtying again.
        dirty_b.store(false, Ordering::Release);
        let accept_task_4 = tokio::spawn({
            let id_b = id_b_srv.clone();
            let pairing = Arc::clone(&pairing_srv);
            let dirty = Arc::clone(&dirty_srv);
            let store_b = Arc::clone(&store_b_srv);
            async move {
                let (stream, _) = listener.accept().await.unwrap();
                handle_inbound_connection(stream, &id_b, "PeerB", &pairing, &store_b, &dirty, None)
                    .await
                    .unwrap();
            }
        });
        send_clipboard_entry_noise(addr_b, &id_a, &store_a, &big_payload)
            .await
            .unwrap();
        accept_task_4.await.unwrap();
        assert!(!dirty_b.load(Ordering::Acquire));
    }

    #[test]
    fn resolve_pair_target_matches_ip_port_name_peer_id_and_bare_ip() {
        let mut map = HashMap::new();
        let addr: SocketAddr = "192.168.1.50:49152".parse().unwrap();
        map.insert(
            "abcd1234".to_owned(),
            DiscoveredPeer {
                peer_id: "abcd1234".to_owned(),
                display_name: "WorkMac".to_owned(),
                addr,
            },
        );
        let discovered = Mutex::new(map);
        assert_eq!(
            resolve_pair_target("10.0.0.2:7777", &discovered),
            Some("10.0.0.2:7777".parse().unwrap())
        );
        assert_eq!(resolve_pair_target("workmac", &discovered), Some(addr));
        assert_eq!(resolve_pair_target("abcd1234", &discovered), Some(addr));
        assert_eq!(resolve_pair_target("192.168.1.50", &discovered), Some(addr));
        assert_eq!(resolve_pair_target("unknown", &discovered), None);
    }

    #[tokio::test]
    async fn inbound_noise_stream_breaks_gracefully_on_idle_timeout() {
        let store_a = Arc::new(Mutex::new(ClipboardStore::open_in_memory().unwrap()));
        let store_b = Arc::new(Mutex::new(ClipboardStore::open_in_memory().unwrap()));
        let id_a = {
            let g = store_a.lock().unwrap();
            load_or_create_identity(&g).unwrap()
        };
        let id_b = {
            let g = store_b.lock().unwrap();
            load_or_create_identity(&g).unwrap()
        };
        let pub_a = id_a.verifying_key().to_bytes();
        let pub_b = id_b.verifying_key().to_bytes();
        store_a
            .lock()
            .unwrap()
            .upsert_trusted_peer(&peer_id_from_pubkey(&pub_b), "B", &pub_b, 1)
            .unwrap();
        store_b
            .lock()
            .unwrap()
            .upsert_trusted_peer(&peer_id_from_pubkey(&pub_a), "A", &pub_a, 1)
            .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let pairing = Arc::new(PairingCoordinator::new());
        let dirty = Arc::new(AtomicBool::new(false));

        let server = tokio::spawn({
            let id_b = id_b.clone();
            let pairing = Arc::clone(&pairing);
            let store_b = Arc::clone(&store_b);
            let dirty = Arc::clone(&dirty);
            async move {
                let (stream, _) = listener.accept().await.unwrap();
                let ctx = InboundContext {
                    local_identity: &id_b,
                    local_name: "B",
                    pairing: &pairing,
                    store: &store_b,
                    remote_dirty: &dirty,
                    on_remote_insert: None,
                };
                handle_inbound_connection_with_timeout(stream, &ctx, Duration::from_millis(30))
                    .await
            }
        });

        // Connect and complete Noise_XX handshake + auth, then leave socket silently stalled.
        let mut client = TcpStream::connect(addr).await.unwrap();
        write_frame(&mut client, &[MODE_SYNC]).await.unwrap();
        let builder = Builder::new(NOISE_PATTERN.parse().unwrap());
        let keypair = builder.generate_keypair().unwrap();
        let mut hs = builder
            .local_private_key(&keypair.private)
            .build_initiator()
            .unwrap();
        let mut buf = vec![0u8; NOISE_BUF_BYTES];
        let n = hs.write_message(&[], &mut buf).unwrap();
        write_frame(&mut client, &buf[..n]).await.unwrap();
        let msg2 = read_frame(&mut client, NOISE_BUF_BYTES).await.unwrap();
        let _ = hs.read_message(&msg2, &mut buf).unwrap();
        let n = hs.write_message(&[], &mut buf).unwrap();
        write_frame(&mut client, &buf[..n]).await.unwrap();
        let remote_static = hs.get_remote_static().unwrap().to_vec();
        let mut transport = hs.into_transport_mode().unwrap();
        let auth = build_noise_auth_proof(&id_a, &keypair.public);
        write_noise_chunked(&mut client, &mut transport, &auth)
            .await
            .unwrap();
        let peer_auth = read_noise_chunked(&mut client, &mut transport, 256)
            .await
            .unwrap();
        verify_noise_auth_proof(&peer_auth, &remote_static, &store_a).unwrap();

        // Keep `client` open without sending data; server must time out cleanly and return Ok(()).
        let srv_res = tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .expect("server did not hang")
            .unwrap();
        assert_eq!(srv_res, Ok(()));
    }
}

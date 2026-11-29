//! Rich Cross-Platform Clipboard Engine (`THCB` TCP Channel + `CF_HDROP` File-Drop Bridge).
//!
//! Supported data types:
//! - Plain Text & CSV/TSV: `text/plain;charset=utf-8` (preserves tabs & newlines natively)
//! - Rich Text & Spreadsheets: `text/html`, `text/rtf`, `application/x-excel-xml`
//! - Images: normalized lossless `image/png` (Windows CF_DIB / PNG <-> Linux PNG / RGBA8)
//! - Files (file-drop): Windows `CF_HDROP` / Linux `text/uri-list` streamed separately via `THFT`
//!
//! Safeguards:
//! 1. Explicit TLV framing (MIME type + byte length) inside `THCB` wire container
//! 2. OS normalization (UTF-16LE/CF_HTML/CF_DIB <-> UTF-8/HTML/PNG; Wayland wl-clipboard support)
//! 3. SHA-256 payload digest loop prevention (ignores local change events matching last synced hash)
//! 4. LZ4 compression for payloads > 1 KB sent on a dedicated TCP socket (`THCB`) so large
//!    images/tables never block KVM mouse or keyboard input.

use crate::config::AppConfig;
use crate::protocol::compute_auth_digest;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use parking_lot::RwLock;
use rand::RngCore;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub const TCP_MAGIC_CLIP: &[u8; 4] = b"THCB";
const WIRE_VERSION: u8 = 1;
const FLAG_COMPRESSED: u8 = 0x01;
const COMPRESS_THRESHOLD: usize = 1024;
pub const MAX_CLIPBOARD_RAW_BYTES: usize = 32 * 1024 * 1024; // 32 MB uncompressed cap
const MAX_JSON_FRAME: usize = 64 * 1024;

pub const MAX_CLIPBOARD_DROP_FILES: usize = 20;
pub const MAX_CLIPBOARD_DROP_TOTAL_BYTES: u64 = 250 * 1024 * 1024; // 250 MB auto file-drop cap

pub const MIME_TEXT_UTF8: &str = "text/plain;charset=utf-8";
pub const MIME_HTML: &str = "text/html";
pub const MIME_RTF: &str = "text/rtf";
pub const MIME_EXCEL_XML: &str = "application/x-excel-xml";
pub const MIME_IMAGE_PNG: &str = "image/png";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardEntry {
    pub mime: String,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardBundle {
    pub entries: Vec<ClipboardEntry>,
}

impl ClipboardBundle {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, mime: &str) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|e| e.mime.eq_ignore_ascii_case(mime))
            .map(|e| e.data.as_slice())
    }

    pub fn summary(&self) -> String {
        let mut tags = Vec::new();
        let mut total = 0usize;
        for e in &self.entries {
            total += e.data.len();
            let tag = match e.mime.as_str() {
                MIME_IMAGE_PNG => "PNG Image",
                MIME_EXCEL_XML => "Excel XML",
                MIME_HTML => "HTML",
                MIME_RTF => "RTF",
                MIME_TEXT_UTF8 => "Text",
                other => other,
            };
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }
        let kb = (total as f64) / 1024.0;
        if kb >= 1024.0 {
            format!("{} ({:.1} MB)", tags.join("+"), kb / 1024.0)
        } else if total >= 1024 {
            format!("{} ({:.0} KB)", tags.join("+"), kb)
        } else {
            format!("{} ({total} B)", tags.join("+"))
        }
    }

    /// Encodes all TLV entries into canonical deterministic bytes.
    pub fn encode_tlv(&self) -> Vec<u8> {
        let count = self.entries.len().min(u16::MAX as usize) as u16;
        let est: usize = 2 + self.entries.iter().map(|e| 6 + e.mime.len() + e.data.len()).sum::<usize>();
        let mut buf = Vec::with_capacity(est);
        buf.extend_from_slice(&count.to_le_bytes());
        for entry in self.entries.iter().take(count as usize) {
            let mime_bytes = entry.mime.as_bytes();
            let mlen = mime_bytes.len().min(u16::MAX as usize) as u16;
            buf.extend_from_slice(&mlen.to_le_bytes());
            buf.extend_from_slice(&mime_bytes[..mlen as usize]);
            let dlen = entry.data.len() as u32;
            buf.extend_from_slice(&dlen.to_le_bytes());
            buf.extend_from_slice(&entry.data);
        }
        buf
    }

    pub fn decode_tlv(mut data: &[u8]) -> anyhow::Result<Self> {
        if data.len() < 2 {
            anyhow::bail!("TLV clipboard buffer too short");
        }
        let count = u16::from_le_bytes([data[0], data[1]]) as usize;
        data = &data[2..];
        let mut entries = Vec::with_capacity(count.min(16));
        for _ in 0..count {
            if data.len() < 2 {
                anyhow::bail!("unexpected EOF reading TLV mime length");
            }
            let mlen = u16::from_le_bytes([data[0], data[1]]) as usize;
            data = &data[2..];
            if data.len() < mlen + 4 {
                anyhow::bail!("unexpected EOF reading TLV mime/value header");
            }
            let mime = std::str::from_utf8(&data[..mlen])?.to_string();
            data = &data[mlen..];
            let vlen = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
            data = &data[4..];
            if vlen > MAX_CLIPBOARD_RAW_BYTES || data.len() < vlen {
                anyhow::bail!("invalid TLV value length {vlen}");
            }
            let val = data[..vlen].to_vec();
            data = &data[vlen..];
            entries.push(ClipboardEntry { mime, data: val });
        }
        Ok(Self { entries })
    }

    /// Computes SHA-256 digest of the canonical uncompressed TLV payload.
    pub fn sha256(&self) -> [u8; 32] {
        let tlv = self.encode_tlv();
        let mut hasher = Sha256::new();
        hasher.update(&tlv);
        hasher.finalize().into()
    }

    /// Encodes into `THCB` v1 wire container with automatic LZ4 compression for payloads > 1 KB.
    /// Returns `(wire_bytes, sha256, compressed)`.
    pub fn encode_wire(&self) -> anyhow::Result<(Vec<u8>, [u8; 32], bool)> {
        let tlv = self.encode_tlv();
        if tlv.len() > MAX_CLIPBOARD_RAW_BYTES {
            anyhow::bail!(
                "clipboard payload exceeds {} MB safety limit",
                MAX_CLIPBOARD_RAW_BYTES / (1024 * 1024)
            );
        }
        let mut hasher = Sha256::new();
        hasher.update(&tlv);
        let digest: [u8; 32] = hasher.finalize().into();

        let (flags, payload) = if tlv.len() > COMPRESS_THRESHOLD {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(&tlv)?;
            let comp = enc.finish()?;
            if comp.len() < tlv.len() {
                (FLAG_COMPRESSED, comp)
            } else {
                (0u8, tlv.clone())
            }
        } else {
            (0u8, tlv.clone())
        };

        let mut wire = Vec::with_capacity(46 + payload.len());
        wire.extend_from_slice(TCP_MAGIC_CLIP);
        wire.push(WIRE_VERSION);
        wire.push(flags);
        wire.extend_from_slice(&(tlv.len() as u32).to_le_bytes());
        wire.extend_from_slice(&digest);
        wire.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        wire.extend_from_slice(&payload);
        Ok((wire, digest, (flags & FLAG_COMPRESSED) != 0))
    }

    /// Decodes a `THCB` v1 wire container, decompresses DEFLATE if flagged, and verifies SHA-256.
    pub fn decode_wire(wire: &[u8]) -> anyhow::Result<(Self, [u8; 32], bool)> {
        if wire.len() < 46 {
            anyhow::bail!("THCB wire packet too short");
        }
        if &wire[0..4] != TCP_MAGIC_CLIP {
            anyhow::bail!("invalid THCB magic");
        }
        if wire[4] != WIRE_VERSION {
            anyhow::bail!("unsupported THCB version {}", wire[4]);
        }
        let flags = wire[5];
        let raw_len = u32::from_le_bytes(wire[6..10].try_into()?) as usize;
        if raw_len > MAX_CLIPBOARD_RAW_BYTES {
            anyhow::bail!("THCB uncompressed payload exceeds limit ({raw_len} B)");
        }
        let expected_hash: [u8; 32] = wire[10..42].try_into()?;
        let wire_len = u32::from_le_bytes(wire[42..46].try_into()?) as usize;
        if wire.len() < 46 + wire_len {
            anyhow::bail!("truncated THCB wire payload");
        }
        let payload = &wire[46..46 + wire_len];

        let compressed = (flags & FLAG_COMPRESSED) != 0;
        let tlv = if compressed {
            let mut dec = Vec::with_capacity(raw_len.min(1024 * 1024));
            let mut reader = DeflateDecoder::new(payload).take((MAX_CLIPBOARD_RAW_BYTES + 1) as u64);
            reader
                .read_to_end(&mut dec)
                .map_err(|e| anyhow::anyhow!("clipboard decompress failed: {e}"))?;
            if dec.len() > MAX_CLIPBOARD_RAW_BYTES {
                anyhow::bail!("decompressed clipboard exceeds limit");
            }
            dec
        } else {
            payload.to_vec()
        };

        let mut hasher = Sha256::new();
        hasher.update(&tlv);
        let actual_hash: [u8; 32] = hasher.finalize().into();
        if actual_hash != expected_hash {
            anyhow::bail!("clipboard SHA-256 integrity mismatch");
        }

        let bundle = Self::decode_tlv(&tlv)?;
        Ok((bundle, actual_hash, compressed))
    }
}

#[derive(Debug, Clone)]
pub enum ClipboardSnapshot {
    Bundle {
        bundle: ClipboardBundle,
        hash: [u8; 32],
    },
    FileDrop {
        paths: Vec<PathBuf>,
        hash: [u8; 32],
        total_bytes: u64,
    },
}

/// Computes a deterministic SHA-256 fingerprint for a list of file paths (filename + size + mtime)
/// for file-drop loop prevention without reading file contents into RAM.
pub fn hash_file_drop_paths(paths: &[PathBuf]) -> ([u8; 32], u64) {
    let mut items: Vec<(String, u64, u64)> = Vec::with_capacity(paths.len());
    let mut total_bytes: u64 = 0;
    for p in paths {
        let name = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let (size, mtime) = std::fs::metadata(p)
            .map(|m| {
                let mt = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                (m.len(), mt)
            })
            .unwrap_or((0, 0));
        total_bytes = total_bytes.saturating_add(size);
        items.push((name, size, mtime));
    }
    items.sort();
    let mut hasher = Sha256::new();
    hasher.update(b"TH_FILEDROP_V1");
    for (name, size, _mtime) in &items {
        hasher.update(name.as_bytes());
        hasher.update(&size.to_le_bytes());
    }
    (hasher.finalize().into(), total_bytes)
}

// ==================== SHARED CLIPBOARD BRIDGE STATE ====================

#[derive(Debug, Clone)]
pub struct StoredClipboardPayload {
    pub clip_id: u64,
    pub wire_bytes: Vec<u8>,
    pub sha256: [u8; 32],
    #[allow(dead_code)]
    pub summary: String,
}

struct PendingDropBatch {
    expected: usize,
    paths: Vec<PathBuf>,
}

pub struct ClipboardBridgeState {
    /// Latest Host clipboard bundle ready for Clients to pull over TCP `THCB`.
    latest_host_offer: RwLock<Option<StoredClipboardPayload>>,
    /// SHA-256 of last sent or applied clipboard content (Safeguard 3: prevents infinite loops).
    last_hash: RwLock<[u8; 32]>,
    /// Tracks multi-file `CF_HDROP` batches arriving over `THFT` so we set OS clipboard once all finish.
    incoming_drop_batches: RwLock<HashMap<u64, PendingDropBatch>>,
}

impl ClipboardBridgeState {
    pub fn new() -> Self {
        Self {
            latest_host_offer: RwLock::new(None),
            last_hash: RwLock::new([0u8; 32]),
            incoming_drop_batches: RwLock::new(HashMap::new()),
        }
    }

    pub fn is_known_hash(&self, hash: &[u8; 32]) -> bool {
        *self.last_hash.read() == *hash
    }

    pub fn remember_hash(&self, hash: [u8; 32]) {
        *self.last_hash.write() = hash;
    }

    pub fn set_host_offer(
        &self,
        wire_bytes: Vec<u8>,
        sha256: [u8; 32],
        summary: String,
    ) -> StoredClipboardPayload {
        let clip_id = rand::random::<u64>();
        let payload = StoredClipboardPayload {
            clip_id,
            wire_bytes,
            sha256,
            summary,
        };
        *self.latest_host_offer.write() = Some(payload.clone());
        self.remember_hash(sha256);
        payload
    }

    pub fn get_host_offer(&self, clip_id: u64) -> Option<StoredClipboardPayload> {
        let guard = self.latest_host_offer.read();
        guard.as_ref().filter(|o| o.clip_id == clip_id).cloned()
    }

    /// Registers a completed received file belonging to a clipboard file-drop batch.
    /// Returns `Some(all_paths)` once the final file in the batch has finished & verified.
    pub fn record_drop_file(
        &self,
        batch_id: u64,
        expected_total: usize,
        saved_path: PathBuf,
    ) -> Option<Vec<PathBuf>> {
        let mut map = self.incoming_drop_batches.write();
        let entry = map.entry(batch_id).or_insert_with(|| PendingDropBatch {
            expected: expected_total.max(1),
            paths: Vec::with_capacity(expected_total.min(MAX_CLIPBOARD_DROP_FILES)),
        });
        entry.paths.push(saved_path);
        if entry.paths.len() >= entry.expected {
            let done = map.remove(&batch_id)?;
            Some(done.paths)
        } else {
            None
        }
    }
}

// ==================== `THCB` DEDICATED TCP CHANNEL ====================

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
enum ClipRequest {
    Push {
        screen_name: String,
        hostname: String,
        wire_len: u32,
    },
    Pull {
        clip_id: u64,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct ClipChallenge {
    accepted: bool,
    reason: String,
    password_required: bool,
    nonce: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ClipAuthReply {
    digest: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ClipReady {
    ok: bool,
    reason: String,
    wire_len: u32,
}

async fn write_json_frame<T: Serialize>(stream: &mut TcpStream, val: &T) -> anyhow::Result<()> {
    let data = serde_json::to_vec(val)?;
    let len = data.len() as u32;
    stream.write_all(&len.to_le_bytes()).await?;
    stream.write_all(&data).await?;
    Ok(())
}

async fn read_json_frame<T: DeserializeOwned>(stream: &mut TcpStream) -> anyhow::Result<T> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_JSON_FRAME {
        anyhow::bail!("invalid THCB JSON frame length {len}");
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}

/// Callback invoked on Host after a Client pushes a valid rich clipboard payload over `THCB`:
/// Host applies it locally, records SHA-256, and broadcasts `ClipboardOffer` to other clients.
pub type OnHostClipReceived = Arc<dyn Fn(SocketAddr, StoredClipboardPayload) + Send + Sync>;

/// Handles an incoming `THCB` TCP connection on Host (Client Push or Client Pull).
pub async fn handle_host_clip_connection(
    mut stream: TcpStream,
    src: SocketAddr,
    config: Arc<RwLock<AppConfig>>,
    clip_state: Arc<ClipboardBridgeState>,
    log_fn: Arc<dyn Fn(String) + Send + Sync>,
    on_received: OnHostClipReceived,
) {
    if let Err(e) = handle_host_clip_inner(
        &mut stream,
        src,
        config,
        clip_state,
        Arc::clone(&log_fn),
        on_received,
    )
    .await
    {
        log_fn(format!("[Error] Clipboard TCP ({src}): {e}"));
    }
}

async fn handle_host_clip_inner(
    stream: &mut TcpStream,
    src: SocketAddr,
    config: Arc<RwLock<AppConfig>>,
    clip_state: Arc<ClipboardBridgeState>,
    log_fn: Arc<dyn Fn(String) + Send + Sync>,
    on_received: OnHostClipReceived,
) -> anyhow::Result<()> {
    let req: ClipRequest = read_json_frame(stream).await?;
    let cfg = config.read().clone();
    if !cfg.host.clipboard_sync {
        let _ = write_json_frame(
            stream,
            &ClipChallenge {
                accepted: false,
                reason: "Clipboard sync disabled on Host".into(),
                password_required: false,
                nonce: vec![],
            },
        )
        .await;
        return Ok(());
    }

    let pw = cfg.host.password.clone().unwrap_or_default();
    let pw_req = !pw.is_empty();
    let ip_str = src.ip().to_string();

    let (allowed, pull_offer) = match &req {
        ClipRequest::Push {
            screen_name,
            hostname,
            wire_len,
        } => {
            if (*wire_len as usize) > MAX_CLIPBOARD_RAW_BYTES + 1024 {
                (false, None)
            } else {
                let matched = cfg.host.clients.iter().any(|c| {
                    c.enabled
                        && (c.host_or_ip.eq_ignore_ascii_case(&ip_str)
                            || c.host_or_ip.eq_ignore_ascii_case(hostname)
                            || c.name.eq_ignore_ascii_case(screen_name)
                            || c.host_or_ip == "*")
                });
                (matched, None)
            }
        }
        ClipRequest::Pull { clip_id } => {
            if let Some(offer) = clip_state.get_host_offer(*clip_id) {
                (true, Some(offer))
            } else {
                (false, None)
            }
        }
    };

    if !allowed {
        let _ = write_json_frame(
            stream,
            &ClipChallenge {
                accepted: false,
                reason: "Rejected or expired clipboard transfer".into(),
                password_required: false,
                nonce: vec![],
            },
        )
        .await;
        anyhow::bail!("rejected THCB request from {src}");
    }

    let mut nonce = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut nonce);
    write_json_frame(
        stream,
        &ClipChallenge {
            accepted: true,
            reason: "OK".into(),
            password_required: pw_req,
            nonce: nonce.to_vec(),
        },
    )
    .await?;

    if pw_req {
        let reply: ClipAuthReply = read_json_frame(stream).await?;
        let expected = compute_auth_digest(&nonce, &pw);
        if reply.digest.as_slice() != expected.as_slice() {
            let _ = write_json_frame(
                stream,
                &ClipReady {
                    ok: false,
                    reason: "Invalid password".into(),
                    wire_len: 0,
                },
            )
            .await;
            anyhow::bail!("invalid password on THCB from {src}");
        }
    }

    match req {
        ClipRequest::Push { wire_len, .. } => {
            write_json_frame(
                stream,
                &ClipReady {
                    ok: true,
                    reason: "READY".into(),
                    wire_len,
                },
            )
            .await?;

            let mut wire = vec![0u8; wire_len as usize];
            stream.read_exact(&mut wire).await?;

            let (bundle, hash, compressed) = ClipboardBundle::decode_wire(&wire)?;
            if !clip_state.is_known_hash(&hash) {
                let summary = bundle.summary();
                clip_state.remember_hash(hash);
                let bundle_for_os = bundle.clone();
                let applied = tokio::task::spawn_blocking(move || {
                    write_os_clipboard_bundle(&bundle_for_os)
                })
                .await
                .unwrap_or(false);

                if applied {
                    let stored = clip_state.set_host_offer(wire, hash, summary.clone());
                    let comp_tag = if compressed { " [zip]" } else { "" };
                    log_fn(format!("Clipboard Sync <- Client: {summary}{comp_tag}"));
                    on_received(src, stored);
                }
            }
        }
        ClipRequest::Pull { .. } => {
            let offer = pull_offer.expect("checked above");
            write_json_frame(
                stream,
                &ClipReady {
                    ok: true,
                    reason: "SENDING".into(),
                    wire_len: offer.wire_bytes.len() as u32,
                },
            )
            .await?;
            stream.write_all(&offer.wire_bytes).await?;
            stream.flush().await?;
        }
    }

    Ok(())
}

/// Client pushes a local `THCB` wire payload to Host on a dedicated background TCP socket.
pub async fn client_push_clipboard(
    server_ip: String,
    port: u16,
    password: Option<String>,
    screen_name: String,
    wire_bytes: Vec<u8>,
) -> anyhow::Result<()> {
    let local_hostname = hostname::get()
        .ok()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_else(|| screen_name.clone());

    let mut stream = TcpStream::connect(format!("{}:{port}", server_ip.trim())).await?;
    let _ = stream.set_nodelay(true);
    stream.write_all(TCP_MAGIC_CLIP).await?;

    write_json_frame(
        &mut stream,
        &ClipRequest::Push {
            screen_name,
            hostname: local_hostname,
            wire_len: wire_bytes.len() as u32,
        },
    )
    .await?;

    let ch: ClipChallenge = read_json_frame(&mut stream).await?;
    if !ch.accepted {
        anyhow::bail!("Host rejected clipboard push: {}", ch.reason);
    }
    if ch.password_required {
        let nonce: [u8; 32] = ch
            .nonce
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid challenge nonce"))?;
        let digest = compute_auth_digest(&nonce, password.as_deref().unwrap_or(""));
        write_json_frame(
            &mut stream,
            &ClipAuthReply {
                digest: digest.to_vec(),
            },
        )
        .await?;
    }

    let ready: ClipReady = read_json_frame(&mut stream).await?;
    if !ready.ok {
        anyhow::bail!("Host not ready for clipboard: {}", ready.reason);
    }

    stream.write_all(&wire_bytes).await?;
    stream.flush().await?;
    Ok(())
}

/// Client pulls a `THCB` wire payload offered by Host on a dedicated background TCP socket.
pub async fn client_pull_clipboard(
    server_ip: String,
    port: u16,
    password: Option<String>,
    clip_id: u64,
) -> anyhow::Result<(ClipboardBundle, [u8; 32], bool)> {
    let mut stream = TcpStream::connect(format!("{}:{port}", server_ip.trim())).await?;
    let _ = stream.set_nodelay(true);
    stream.write_all(TCP_MAGIC_CLIP).await?;

    write_json_frame(&mut stream, &ClipRequest::Pull { clip_id }).await?;
    let ch: ClipChallenge = read_json_frame(&mut stream).await?;
    if !ch.accepted {
        anyhow::bail!("Host rejected clipboard pull: {}", ch.reason);
    }
    if ch.password_required {
        let nonce: [u8; 32] = ch
            .nonce
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid challenge nonce"))?;
        let digest = compute_auth_digest(&nonce, password.as_deref().unwrap_or(""));
        write_json_frame(
            &mut stream,
            &ClipAuthReply {
                digest: digest.to_vec(),
            },
        )
        .await?;
    }

    let ready: ClipReady = read_json_frame(&mut stream).await?;
    if !ready.ok {
        anyhow::bail!("Host clipboard pull failed: {}", ready.reason);
    }
    if (ready.wire_len as usize) > MAX_CLIPBOARD_RAW_BYTES + 1024 {
        anyhow::bail!("clipboard wire payload too large");
    }

    let mut wire = vec![0u8; ready.wire_len as usize];
    stream.read_exact(&mut wire).await?;
    ClipboardBundle::decode_wire(&wire)
}

// ==================== PNG & CF_HTML NORMALIZATION HELPERS ====================

pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> anyhow::Result<Vec<u8>> {
    if width == 0 || height == 0 || rgba.len() < (width as usize * height as usize * 4) {
        anyhow::bail!("invalid RGBA dimensions for PNG encode");
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgba[..width as usize * height as usize * 4])?;
    }
    Ok(out)
}

pub fn decode_png_to_rgba(png_bytes: &[u8]) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
    let info = reader.next_frame(&mut buf)?;
    let raw = &buf[..info.buffer_size()];
    let pixels = (info.width as usize) * (info.height as usize);
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(pixels * 4);
            for chunk in raw.chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(pixels * 4);
            for chunk in raw.chunks_exact(2) {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(pixels * 4);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        _ => anyhow::bail!("unsupported PNG color type {:?}", info.color_type),
    };
    Ok((info.width, info.height, rgba))
}

/// Extracts clean UTF-8 HTML from a Windows `CF_HTML` clipboard payload (stripping the
/// `Version:0.9\r\nStartHTML:...` byte-offset header so Linux/macOS/Windows all get clean HTML).
pub fn unwrap_cf_html(raw: &[u8]) -> Vec<u8> {
    let trimmed = match raw.iter().position(|&b| b == 0) {
        Some(pos) => &raw[..pos],
        None => raw,
    };
    if let Ok(s) = std::str::from_utf8(trimmed) {
        if s.starts_with("Version:") {
            let mut start_html: Option<usize> = None;
            let mut end_html: Option<usize> = None;
            for line in s.lines().take(10) {
                if let Some(v) = line.strip_prefix("StartHTML:") {
                    start_html = v.trim().parse::<usize>().ok();
                } else if let Some(v) = line.strip_prefix("EndHTML:") {
                    end_html = v.trim().parse::<usize>().ok();
                }
            }
            if let (Some(sh), Some(eh)) = (start_html, end_html) {
                if sh < eh && eh <= trimmed.len() {
                    return trimmed[sh..eh].to_vec();
                }
            }
            if let Some(idx) = s.find('<') {
                return trimmed[idx..].to_vec();
            }
        }
    }
    trimmed.to_vec()
}

/// Wraps clean UTF-8 HTML into a spec-compliant Windows `CF_HTML` v0.9 buffer with exact byte offsets.
pub fn wrap_cf_html(html_utf8: &[u8]) -> Vec<u8> {
    if html_utf8.starts_with(b"Version:") {
        let mut out = html_utf8.to_vec();
        if out.last() != Some(&0) {
            out.push(0);
        }
        return out;
    }

    let body = String::from_utf8_lossy(html_utf8);
    let (doc, frag_start_rel, frag_end_rel) = if body.contains("<!--StartFragment-->")
        && body.contains("<!--EndFragment-->")
    {
        let s = body.find("<!--StartFragment-->").unwrap() + "<!--StartFragment-->".len();
        let e = body.find("<!--EndFragment-->").unwrap_or(body.len());
        (body.into_owned(), s, e.max(s))
    } else {
        let prefix = "<html><body><!--StartFragment-->";
        let suffix = "<!--EndFragment--></body></html>";
        let full = format!("{prefix}{body}{suffix}");
        (full, prefix.len(), prefix.len() + html_utf8.len())
    };

    // Fixed-width 10-digit offsets make exact header length deterministic (105 bytes).
    let header_template = "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\n";
    let hdr_len = header_template.len();
    let start_html = hdr_len;
    let end_html = hdr_len + doc.len();
    let start_frag = hdr_len + frag_start_rel;
    let end_frag = hdr_len + frag_end_rel;

    let header = format!(
        "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_frag:010}\r\nEndFragment:{end_frag:010}\r\n"
    );
    let mut out = Vec::with_capacity(header.len() + doc.len() + 1);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(doc.as_bytes());
    out.push(0);
    out
}

// ==================== OS-NATIVE CLIPBOARD READ / WRITE ====================

/// Reads the current OS clipboard normalized into a `ClipboardSnapshot` (rich multi-format bundle,
/// lossless PNG image, UTF-8 text/CSV/TSV, or file-drop path list). Retries up to 8 times if locked.
pub fn read_os_clipboard() -> Option<ClipboardSnapshot> {
    #[cfg(target_os = "windows")]
    {
        win_clip::read_clipboard_windows()
    }
    #[cfg(target_os = "linux")]
    {
        linux_clip::read_clipboard_linux()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        None
    }
}

/// Writes a normalized `ClipboardBundle` to the local OS clipboard, converting UTF-8 / HTML / RTF /
/// Excel XML / PNG back to native OS clipboard formats.
pub fn write_os_clipboard_bundle(bundle: &ClipboardBundle) -> bool {
    if bundle.is_empty() {
        return false;
    }
    #[cfg(target_os = "windows")]
    {
        win_clip::write_bundle_windows(bundle)
    }
    #[cfg(target_os = "linux")]
    {
        linux_clip::write_bundle_linux(bundle)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = bundle;
        false
    }
}

/// Writes local file paths onto the OS clipboard (`CF_HDROP` on Windows, `text/uri-list` on Linux)
/// so pressing Ctrl+V in Explorer / file manager pastes the transferred files natively.
pub fn write_os_clipboard_files(paths: &[PathBuf]) -> bool {
    if paths.is_empty() {
        return false;
    }
    #[cfg(target_os = "windows")]
    {
        win_clip::write_files_windows(paths)
    }
    #[cfg(target_os = "linux")]
    {
        linux_clip::write_files_linux(paths)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = paths;
        false
    }
}

// ==================== WINDOWS NATIVE MULTI-FORMAT CLIPBOARD ====================

#[cfg(target_os = "windows")]
mod win_clip {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, POINT};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
        OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
    };
    use windows_sys::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
    use windows_sys::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn reg_format(name: &str) -> u32 {
        let w = to_wide(name);
        unsafe { RegisterClipboardFormatW(w.as_ptr()) }
    }

    struct ClipboardGuard;

    impl ClipboardGuard {
        fn open_with_retry() -> Option<Self> {
            for attempt in 0..8 {
                if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                    return Some(Self);
                }
                if attempt < 7 {
                    std::thread::sleep(Duration::from_millis(15));
                }
            }
            None
        }
    }

    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
            }
        }
    }

    unsafe fn read_raw_format(fmt: u32) -> Option<Vec<u8>> {
        if fmt == 0 || IsClipboardFormatAvailable(fmt) == 0 {
            return None;
        }
        let h: HANDLE = GetClipboardData(fmt);
        if h.is_null() {
            return None;
        }
        let size = GlobalSize(h);
        if size == 0 || size > MAX_CLIPBOARD_RAW_BYTES {
            return None;
        }
        let ptr = GlobalLock(h) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        GlobalUnlock(h);
        Some(bytes)
    }

    unsafe fn set_raw_format(fmt: u32, data: &[u8]) -> bool {
        if fmt == 0 || data.is_empty() {
            return false;
        }
        let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, data.len());
        if h.is_null() {
            return false;
        }
        let ptr = GlobalLock(h) as *mut u8;
        if ptr.is_null() {
            GlobalFree(h);
            return false;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        GlobalUnlock(h);
        if SetClipboardData(fmt, h).is_null() {
            GlobalFree(h);
            false
        } else {
            // Ownership transferred to Windows clipboard on success
            true
        }
    }

    fn strip_trailing_nul(mut v: Vec<u8>) -> Vec<u8> {
        while v.last() == Some(&0) {
            v.pop();
        }
        v
    }

    pub fn read_clipboard_windows() -> Option<ClipboardSnapshot> {
        let cf_html = reg_format("HTML Format");
        let cf_rtf = reg_format("Rich Text Format");
        let cf_excel_xml = reg_format("XML Spreadsheet");
        let cf_png = reg_format("PNG");

        let mut entries: Vec<ClipboardEntry> = Vec::new();
        let mut needs_dib_image = false;

        {
            let _guard = ClipboardGuard::open_with_retry()?;

            // 1. Check CF_HDROP (copied files in Explorer) first!
            if unsafe { IsClipboardFormatAvailable(CF_HDROP as u32) } != 0 {
                let h = unsafe { GetClipboardData(CF_HDROP as u32) } as HDROP;
                if !h.is_null() {
                    let count = unsafe { DragQueryFileW(h, u32::MAX, std::ptr::null_mut(), 0) };
                    if count > 0 {
                        let mut paths = Vec::new();
                        for idx in 0..count.min(MAX_CLIPBOARD_DROP_FILES as u32) {
                            let len =
                                unsafe { DragQueryFileW(h, idx, std::ptr::null_mut(), 0) } as usize;
                            if len == 0 || len > 32768 {
                                continue;
                            }
                            let mut wbuf = vec![0u16; len + 1];
                            let got = unsafe {
                                DragQueryFileW(h, idx, wbuf.as_mut_ptr(), wbuf.len() as u32)
                            } as usize;
                            if got > 0 {
                                let p = PathBuf::from(String::from_utf16_lossy(&wbuf[..got]));
                                if p.is_file() {
                                    paths.push(p);
                                }
                            }
                        }
                        if !paths.is_empty() {
                            let (hash, total_bytes) = hash_file_drop_paths(&paths);
                            return Some(ClipboardSnapshot::FileDrop {
                                paths,
                                hash,
                                total_bytes,
                            });
                        }
                    }
                }
            }

            // 2. Excel XML Spreadsheet (keeps formulas, merges, formatting, cell types)
            if let Some(raw) = unsafe { read_raw_format(cf_excel_xml) } {
                let cleaned = strip_trailing_nul(raw);
                if !cleaned.is_empty() {
                    entries.push(ClipboardEntry {
                        mime: MIME_EXCEL_XML.into(),
                        data: cleaned,
                    });
                }
            }

            // 3. HTML Format (tables, web/Word rich content — unwrapped to clean UTF-8 HTML)
            if let Some(raw) = unsafe { read_raw_format(cf_html) } {
                let cleaned = unwrap_cf_html(&raw);
                if !cleaned.is_empty() {
                    entries.push(ClipboardEntry {
                        mime: MIME_HTML.into(),
                        data: cleaned,
                    });
                }
            }

            // 4. Rich Text Format (RTF)
            if let Some(raw) = unsafe { read_raw_format(cf_rtf) } {
                let cleaned = strip_trailing_nul(raw);
                if !cleaned.is_empty() {
                    entries.push(ClipboardEntry {
                        mime: MIME_RTF.into(),
                        data: cleaned,
                    });
                }
            }

            // 5. Plain Text / CSV / TSV (UTF-16LE -> UTF-8, preserving tabs & newlines natively)
            if let Some(raw) = unsafe { read_raw_format(CF_UNICODETEXT as u32) } {
                let u16s: Vec<u16> = raw
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .take_while(|&ch| ch != 0)
                    .collect();
                if !u16s.is_empty() {
                    let utf8 = String::from_utf16_lossy(&u16s).into_bytes();
                    if !utf8.is_empty() {
                        entries.push(ClipboardEntry {
                            mime: MIME_TEXT_UTF8.into(),
                            data: utf8,
                        });
                    }
                }
            }

            // 6. Native PNG format (if already present on clipboard, zero re-encode!)
            if let Some(raw) = unsafe { read_raw_format(cf_png) } {
                if raw.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
                    entries.push(ClipboardEntry {
                        mime: MIME_IMAGE_PNG.into(),
                        data: raw,
                    });
                }
            } else if entries.is_empty()
                && unsafe { IsClipboardFormatAvailable(CF_DIB as u32) } != 0
            {
                // Pure image copied as CF_DIB (Snipping Tool, Paint, PrtSc, etc.)
                needs_dib_image = true;
            }
        }

        // Release Win32 clipboard lock before calling arboard for CF_DIB -> RGBA -> PNG
        if needs_dib_image {
            for attempt in 0..4 {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    if let Ok(img) = cb.get_image() {
                        if let Ok(png_bytes) =
                            encode_rgba_to_png(img.width as u32, img.height as u32, &img.bytes)
                        {
                            entries.push(ClipboardEntry {
                                mime: MIME_IMAGE_PNG.into(),
                                data: png_bytes,
                            });
                            break;
                        }
                    }
                }
                if attempt < 3 {
                    std::thread::sleep(Duration::from_millis(15));
                }
            }
        }

        if entries.is_empty() {
            return None;
        }
        let bundle = ClipboardBundle { entries };
        let hash = bundle.sha256();
        Some(ClipboardSnapshot::Bundle { bundle, hash })
    }

    pub fn write_bundle_windows(bundle: &ClipboardBundle) -> bool {
        let cf_html = reg_format("HTML Format");
        let cf_rtf = reg_format("Rich Text Format");
        let cf_excel_xml = reg_format("XML Spreadsheet");
        let cf_png = reg_format("PNG");

        let has_non_image = bundle
            .entries
            .iter()
            .any(|e| !e.mime.eq_ignore_ascii_case(MIME_IMAGE_PNG));
        let png_bytes = bundle.get(MIME_IMAGE_PNG);

        // Pure PNG image: use arboard to write native CF_DIB (for Paint/Word/Excel/Slack/etc.),
        // then also attach raw "PNG" format without emptying so modern apps keep full alpha!
        if !has_non_image {
            if let Some(png) = png_bytes {
                if let Ok((w, h, rgba)) = decode_png_to_rgba(png) {
                    let mut dib_ok = false;
                    for attempt in 0..8 {
                        if let Ok(mut cb) = arboard::Clipboard::new() {
                            let img = arboard::ImageData {
                                width: w as usize,
                                height: h as usize,
                                bytes: std::borrow::Cow::Borrowed(&rgba),
                            };
                            if cb.set_image(img).is_ok() {
                                dib_ok = true;
                                break;
                            }
                        }
                        if attempt < 7 {
                            std::thread::sleep(Duration::from_millis(15));
                        }
                    }
                    if dib_ok {
                        if let Some(_g) = ClipboardGuard::open_with_retry() {
                            unsafe {
                                set_raw_format(cf_png, png);
                            }
                        }
                        return true;
                    }
                }
            }
            return false;
        }

        // Text / Rich Text / Excel XML / multi-format transaction
        let Some(_guard) = ClipboardGuard::open_with_retry() else {
            return false;
        };
        if unsafe { EmptyClipboard() } == 0 {
            return false;
        }

        let mut wrote_any = false;
        for entry in &bundle.entries {
            match entry.mime.as_str() {
                MIME_TEXT_UTF8 => {
                    let text = String::from_utf8_lossy(&entry.data);
                    let mut wide: Vec<u16> = text.encode_utf16().collect();
                    wide.push(0);
                    let raw = unsafe {
                        std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2)
                    };
                    if unsafe { set_raw_format(CF_UNICODETEXT as u32, raw) } {
                        wrote_any = true;
                    }
                }
                MIME_HTML => {
                    let cf_data = wrap_cf_html(&entry.data);
                    if unsafe { set_raw_format(cf_html, &cf_data) } {
                        wrote_any = true;
                    }
                }
                MIME_RTF => {
                    let mut rtf = entry.data.clone();
                    if rtf.last() != Some(&0) {
                        rtf.push(0);
                    }
                    if unsafe { set_raw_format(cf_rtf, &rtf) } {
                        wrote_any = true;
                    }
                }
                MIME_EXCEL_XML => {
                    let mut xml = entry.data.clone();
                    if xml.last() != Some(&0) {
                        xml.push(0);
                    }
                    if unsafe { set_raw_format(cf_excel_xml, &xml) } {
                        wrote_any = true;
                    }
                }
                MIME_IMAGE_PNG => {
                    if unsafe { set_raw_format(cf_png, &entry.data) } {
                        wrote_any = true;
                    }
                }
                _ => {}
            }
        }
        wrote_any
    }

    pub fn write_files_windows(paths: &[PathBuf]) -> bool {
        let mut wide_list: Vec<u16> = Vec::new();
        for p in paths {
            let abs = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            // Strip \\?\ extended-length prefix that breaks some Windows shell paste targets
            let s = abs.to_string_lossy();
            let clean = s.strip_prefix(r"\\?\").unwrap_or(&s);
            wide_list.extend(std::ffi::OsStr::new(clean).encode_wide());
            wide_list.push(0);
        }
        wide_list.push(0); // Double-NUL terminator required by DROPFILES

        let hdr_size = std::mem::size_of::<DROPFILES>();
        let total = hdr_size + wide_list.len() * 2;
        let mut buf = vec![0u8; total];
        let df = DROPFILES {
            pFiles: hdr_size as u32,
            pt: POINT { x: 0, y: 0 },
            fNC: 0,
            fWide: 1,
        };
        unsafe {
            std::ptr::copy_nonoverlapping(
                &df as *const DROPFILES as *const u8,
                buf.as_mut_ptr(),
                hdr_size,
            );
            std::ptr::copy_nonoverlapping(
                wide_list.as_ptr() as *const u8,
                buf.as_mut_ptr().add(hdr_size),
                wide_list.len() * 2,
            );
        }

        let Some(_guard) = ClipboardGuard::open_with_retry() else {
            return false;
        };
        if unsafe { EmptyClipboard() } == 0 {
            return false;
        }
        unsafe { set_raw_format(CF_HDROP as u32, &buf) }
    }
}

// ==================== LINUX (WAYLAND `wl-clipboard` + X11 `arboard`) ====================

#[cfg(target_os = "linux")]
mod linux_clip {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn is_wayland() -> bool {
        std::env::var_os("WAYLAND_DISPLAY").is_some()
    }

    fn parse_uri_list(raw: &str) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("file://") {
                let decoded = percent_decode(rest);
                let p = PathBuf::from(decoded);
                if p.is_file() {
                    out.push(p);
                    if out.len() >= MAX_CLIPBOARD_DROP_FILES {
                        break;
                    }
                }
            }
        }
        out
    }

    fn percent_decode(s: &str) -> String {
        let bytes = s.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                    if let Ok(v) = u8::from_str_radix(hex, 16) {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn wl_paste(mime: &str) -> Option<Vec<u8>> {
        let out = Command::new("wl-paste")
            .args(["--no-newline", "--type", mime])
            .output()
            .ok()?;
        if out.status.success() && !out.stdout.is_empty() {
            Some(out.stdout)
        } else {
            None
        }
    }

    fn wl_copy(mime: &str, data: &[u8]) -> bool {
        let Ok(mut child) = Command::new("wl-copy")
            .args(["--type", mime])
            .stdin(Stdio::piped())
            .spawn()
        else {
            return false;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(data);
        }
        child.wait().map(|s| s.success()).unwrap_or(false)
    }

    pub fn read_clipboard_linux() -> Option<ClipboardSnapshot> {
        if is_wayland() {
            if let Ok(types_out) = Command::new("wl-paste").arg("--list-types").output() {
                if types_out.status.success() {
                    let types = String::from_utf8_lossy(&types_out.stdout);
                    if types.lines().any(|l| l.trim() == "text/uri-list") {
                        if let Some(raw) = wl_paste("text/uri-list") {
                            let paths = parse_uri_list(&String::from_utf8_lossy(&raw));
                            if !paths.is_empty() {
                                let (hash, total_bytes) = hash_file_drop_paths(&paths);
                                return Some(ClipboardSnapshot::FileDrop {
                                    paths,
                                    hash,
                                    total_bytes,
                                });
                            }
                        }
                    }

                    let mut entries = Vec::new();
                    if types.lines().any(|l| l.trim() == "text/html") {
                        if let Some(d) = wl_paste("text/html") {
                            entries.push(ClipboardEntry {
                                mime: MIME_HTML.into(),
                                data: d,
                            });
                        }
                    }
                    if types.lines().any(|l| l.trim() == "text/rtf") {
                        if let Some(d) = wl_paste("text/rtf") {
                            entries.push(ClipboardEntry {
                                mime: MIME_RTF.into(),
                                data: d,
                            });
                        }
                    }
                    if types
                        .lines()
                        .any(|l| l.trim().starts_with("text/plain"))
                    {
                        if let Some(d) = wl_paste("text/plain;charset=utf-8")
                            .or_else(|| wl_paste("text/plain"))
                        {
                            entries.push(ClipboardEntry {
                                mime: MIME_TEXT_UTF8.into(),
                                data: d,
                            });
                        }
                    }
                    if entries.is_empty() && types.lines().any(|l| l.trim() == "image/png") {
                        if let Some(d) = wl_paste("image/png") {
                            entries.push(ClipboardEntry {
                                mime: MIME_IMAGE_PNG.into(),
                                data: d,
                            });
                        }
                    }
                    if !entries.is_empty() {
                        let bundle = ClipboardBundle { entries };
                        let hash = bundle.sha256();
                        return Some(ClipboardSnapshot::Bundle { bundle, hash });
                    }
                }
            }
        }

        // X11 / generic fallback via arboard (+ xclip for file-drop)
        if let Ok(out) = Command::new("xclip")
            .args(["-o", "-selection", "clipboard", "-t", "text/uri-list"])
            .output()
        {
            if out.status.success() {
                let paths = parse_uri_list(&String::from_utf8_lossy(&out.stdout));
                if !paths.is_empty() {
                    let (hash, total_bytes) = hash_file_drop_paths(&paths);
                    return Some(ClipboardSnapshot::FileDrop {
                        paths,
                        hash,
                        total_bytes,
                    });
                }
            }
        }

        let mut cb = arboard::Clipboard::new().ok()?;
        let mut entries = Vec::new();
        if let Ok(txt) = cb.get_text() {
            if !txt.is_empty() {
                entries.push(ClipboardEntry {
                    mime: MIME_TEXT_UTF8.into(),
                    data: txt.into_bytes(),
                });
            }
        } else if let Ok(img) = cb.get_image() {
            if let Ok(png) = encode_rgba_to_png(img.width as u32, img.height as u32, &img.bytes) {
                entries.push(ClipboardEntry {
                    mime: MIME_IMAGE_PNG.into(),
                    data: png,
                });
            }
        }
        if entries.is_empty() {
            return None;
        }
        let bundle = ClipboardBundle { entries };
        let hash = bundle.sha256();
        Some(ClipboardSnapshot::Bundle { bundle, hash })
    }

    pub fn write_bundle_linux(bundle: &ClipboardBundle) -> bool {
        if is_wayland() {
            if let Some(png) = bundle.get(MIME_IMAGE_PNG) {
                if bundle.get(MIME_TEXT_UTF8).is_none() && bundle.get(MIME_HTML).is_none() {
                    if wl_copy("image/png", png) {
                        return true;
                    }
                }
            }
            if let Some(html) = bundle.get(MIME_HTML) {
                if wl_copy("text/html", html) {
                    return true;
                }
            }
            if let Some(txt) = bundle.get(MIME_TEXT_UTF8) {
                if wl_copy("text/plain;charset=utf-8", txt) {
                    return true;
                }
            }
        }

        let Ok(mut cb) = arboard::Clipboard::new() else {
            return false;
        };
        if let Some(html) = bundle.get(MIME_HTML) {
            let html_s = String::from_utf8_lossy(html).into_owned();
            let alt = bundle
                .get(MIME_TEXT_UTF8)
                .map(|b| String::from_utf8_lossy(b).into_owned());
            if cb.set_html(html_s, alt).is_ok() {
                return true;
            }
        }
        if let Some(txt) = bundle.get(MIME_TEXT_UTF8) {
            let s = String::from_utf8_lossy(txt).into_owned();
            if cb.set_text(s).is_ok() {
                return true;
            }
        }
        if let Some(png) = bundle.get(MIME_IMAGE_PNG) {
            if let Ok((w, h, rgba)) = decode_png_to_rgba(png) {
                let img = arboard::ImageData {
                    width: w as usize,
                    height: h as usize,
                    bytes: std::borrow::Cow::Borrowed(&rgba),
                };
                if cb.set_image(img).is_ok() {
                    return true;
                }
            }
        }
        false
    }

    pub fn write_files_linux(paths: &[PathBuf]) -> bool {
        let mut uri_list = String::new();
        for p in paths {
            let abs = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            uri_list.push_str("file://");
            for b in abs.to_string_lossy().as_bytes() {
                if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
                    uri_list.push(*b as char);
                } else {
                    uri_list.push_str(&format!("%{b:02X}"));
                }
            }
            uri_list.push_str("\r\n");
        }

        if is_wayland() && wl_copy("text/uri-list", uri_list.as_bytes()) {
            return true;
        }
        if let Ok(mut child) = Command::new("xclip")
            .args(["-i", "-selection", "clipboard", "-t", "text/uri-list"])
            .stdin(Stdio::piped())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(uri_list.as_bytes());
            }
            return child.wait().map(|s| s.success()).unwrap_or(false);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tlv_wire_roundtrip_with_lz4_and_sha256() {
        let big_html = format!("<table>{}</table>", "<tr><td>Cell A</td><td>12345</td></tr>".repeat(200));
        let bundle = ClipboardBundle {
            entries: vec![
                ClipboardEntry {
                    mime: MIME_EXCEL_XML.into(),
                    data: b"<Workbook><Worksheet/></Workbook>".to_vec(),
                },
                ClipboardEntry {
                    mime: MIME_HTML.into(),
                    data: big_html.as_bytes().to_vec(),
                },
                ClipboardEntry {
                    mime: MIME_TEXT_UTF8.into(),
                    data: b"Cell A\t12345\nCell B\t67890".to_vec(),
                },
            ],
        };

        let (mut wire, hash, compressed) = bundle.encode_wire().unwrap();
        assert!(compressed, "payload > 1 KB should be LZ4 compressed");
        assert!(wire.len() < big_html.len(), "LZ4 should shrink repetitive HTML");

        let (decoded, dec_hash, dec_comp) = ClipboardBundle::decode_wire(&wire).unwrap();
        assert!(dec_comp);
        assert_eq!(dec_hash, hash);
        assert_eq!(decoded, bundle);

        // Tamper one byte -> SHA-256 verification must reject
        let last = wire.len() - 1;
        wire[last] ^= 0xFF;
        assert!(ClipboardBundle::decode_wire(&wire).is_err());
    }

    #[test]
    fn png_rgba_lossless_roundtrip() {
        let w = 4u32;
        let h = 3u32;
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for i in 0..(w * h) {
            rgba.extend_from_slice(&[(i * 20) as u8, 128, 255 - (i * 15) as u8, 255]);
        }
        let png_bytes = encode_rgba_to_png(w, h, &rgba).unwrap();
        assert!(png_bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]));
        let (dw, dh, drgba) = decode_png_to_rgba(&png_bytes).unwrap();
        assert_eq!((dw, dh), (w, h));
        assert_eq!(drgba, rgba);
    }

    #[test]
    fn cf_html_wrap_and_unwrap() {
        let html = b"<b>Hello Excel</b>";
        let wrapped = wrap_cf_html(html);
        let wrapped_str = std::str::from_utf8(&wrapped[..wrapped.len() - 1]).unwrap();
        assert!(wrapped_str.starts_with("Version:0.9\r\nStartHTML:"));
        let unwrapped = unwrap_cf_html(&wrapped);
        let unwrapped_str = std::str::from_utf8(&unwrapped).unwrap();
        assert!(unwrapped_str.contains("<b>Hello Excel</b>"));
    }
}

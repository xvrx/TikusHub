//! Streaming TCP File Transfer Bridge (`THFT` channel on the shared port).
//! Supports both Host -> Client (`Offer` + `Pull`) and Client -> Host (`Push`)
//! in 64 KB chunks with streaming SHA-256 integrity verification and zero RAM spikes.

use crate::clipboard::{self, ClipboardBridgeState};
use crate::config::AppConfig;
use crate::platform;
use crate::protocol::compute_auth_digest;
use parking_lot::RwLock;
use rand::RngCore;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub const TCP_MAGIC_KVM: &[u8; 4] = b"THKV";
pub const TCP_MAGIC_FILE: &[u8; 4] = b"THFT";
const CHUNK_SIZE: usize = 64 * 1024;
const MAX_JSON_FRAME: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct TransferRecord {
    pub id: String,
    pub direction: String, // "SEND" | "RECV"
    pub peer_name: String,
    pub filename: String,
    pub total_bytes: u64,
    pub transferred_bytes: u64,
    pub speed_mbps: f64,
    pub status: String, // "OFFERED" | "TRANSFERRING" | "VERIFIED" | "ERROR"
    pub saved_path: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IncomingFileOffer {
    pub transfer_id: u64,
    pub filename: String,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct PendingHostOffer {
    pub transfer_id: u64,
    pub record_id: String,
    #[allow(dead_code)]
    pub client_id: String,
    pub client_name: String,
    pub filename: String,
    pub file_path: PathBuf,
    pub size: u64,
}

pub struct FileBridgeState {
    transfers: RwLock<Vec<TransferRecord>>,
    pending_host_offers: RwLock<HashMap<u64, PendingHostOffer>>,
    pending_client_offers: RwLock<Vec<IncomingFileOffer>>,
}

impl FileBridgeState {
    pub fn new() -> Self {
        Self {
            transfers: RwLock::new(Vec::new()),
            pending_host_offers: RwLock::new(HashMap::new()),
            pending_client_offers: RwLock::new(Vec::new()),
        }
    }

    pub fn list_transfers(&self) -> Vec<TransferRecord> {
        self.transfers.read().clone()
    }

    pub fn clear_completed(&self) {
        self.transfers
            .write()
            .retain(|t| t.status == "TRANSFERRING" || t.status == "OFFERED");
    }

    pub fn list_incoming_offers(&self) -> Vec<IncomingFileOffer> {
        self.pending_client_offers.read().clone()
    }

    pub fn add_incoming_offer(&self, offer: IncomingFileOffer) {
        let mut guard = self.pending_client_offers.write();
        if !guard.iter().any(|o| o.transfer_id == offer.transfer_id) {
            guard.push(offer);
        }
    }

    pub fn take_incoming_offer(&self, transfer_id: u64) -> Option<IncomingFileOffer> {
        let mut guard = self.pending_client_offers.write();
        let idx = guard.iter().position(|o| o.transfer_id == transfer_id)?;
        Some(guard.remove(idx))
    }

    pub fn register_host_offer(
        &self,
        client_id: String,
        client_name: String,
        file_path: PathBuf,
    ) -> anyhow::Result<PendingHostOffer> {
        let meta = std::fs::metadata(&file_path)?;
        if !meta.is_file() {
            anyhow::bail!("Selected path is not a regular file");
        }
        let filename = file_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file.bin".into());
        let size = meta.len();
        let transfer_id = rand::random::<u64>();
        let record_id = format!("tx-{transfer_id:x}");

        self.upsert_transfer(TransferRecord {
            id: record_id.clone(),
            direction: "SEND".into(),
            peer_name: client_name.clone(),
            filename: filename.clone(),
            total_bytes: size,
            transferred_bytes: 0,
            speed_mbps: 0.0,
            status: "OFFERED".into(),
            saved_path: None,
            error: None,
        });

        let offer = PendingHostOffer {
            transfer_id,
            record_id,
            client_id,
            client_name,
            filename,
            file_path,
            size,
        };
        self.pending_host_offers
            .write()
            .insert(transfer_id, offer.clone());
        Ok(offer)
    }

    pub fn take_host_offer(&self, transfer_id: u64) -> Option<PendingHostOffer> {
        self.pending_host_offers.write().remove(&transfer_id)
    }

    pub fn upsert_transfer(&self, rec: TransferRecord) {
        let mut guard = self.transfers.write();
        if let Some(existing) = guard.iter_mut().find(|r| r.id == rec.id) {
            *existing = rec;
        } else {
            guard.insert(0, rec);
            if guard.len() > 25 {
                guard.truncate(25);
            }
        }
    }

    pub fn update_progress(&self, id: &str, transferred: u64, speed_mbps: f64, status: &str) {
        let mut guard = self.transfers.write();
        if let Some(r) = guard.iter_mut().find(|r| r.id == id) {
            r.transferred_bytes = transferred;
            r.speed_mbps = speed_mbps;
            r.status = status.into();
        }
    }

    pub fn mark_done(&self, id: &str, saved_path: Option<String>) {
        let mut guard = self.transfers.write();
        if let Some(r) = guard.iter_mut().find(|r| r.id == id) {
            r.transferred_bytes = r.total_bytes;
            r.status = "VERIFIED".into();
            r.saved_path = saved_path;
        }
    }

    pub fn mark_error(&self, id: &str, err: String) {
        let mut guard = self.transfers.write();
        if let Some(r) = guard.iter_mut().find(|r| r.id == id) {
            r.status = "ERROR".into();
            r.error = Some(err);
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
enum BridgeRequest {
    Push {
        screen_name: String,
        hostname: String,
        filename: String,
        size: u64,
        #[serde(default)]
        drop_batch_id: Option<u64>,
        #[serde(default)]
        drop_batch_total: Option<u32>,
    },
    Pull {
        transfer_id: u64,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct BridgeChallenge {
    accepted: bool,
    reason: String,
    password_required: bool,
    nonce: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize)]
struct BridgeAuthReply {
    digest: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize)]
struct BridgeReady {
    ok: bool,
    reason: String,
    filename: String,
    size: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct BridgeFinish {
    ok: bool,
    reason: String,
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
        anyhow::bail!("invalid JSON frame length {len}");
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}

fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "received.bin".into());
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "received.bin".into()
    } else {
        cleaned
    }
}

fn unique_dest_path(dir: &Path, filename: &str) -> PathBuf {
    let safe = sanitize_filename(filename);
    let candidate = dir.join(&safe);
    if !candidate.exists() {
        return candidate;
    }
    let stem = Path::new(&safe)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    let ext = Path::new(&safe)
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();

    for i in 1..10000 {
        let p = dir.join(format!("{stem} ({i}){ext}"));
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{stem}_{}{ext}", rand::random::<u32>()))
}

/// Handles an incoming `THFT` TCP connection on the Host side (either Client Push or Client Pull).
pub async fn handle_host_file_connection(
    mut stream: TcpStream,
    src: SocketAddr,
    config: Arc<RwLock<AppConfig>>,
    bridge: Arc<FileBridgeState>,
    clip_state: Arc<ClipboardBridgeState>,
    log_fn: Arc<dyn Fn(String) + Send + Sync>,
) {
    if let Err(err) = handle_host_file_connection_inner(
        &mut stream,
        src,
        config,
        bridge,
        clip_state,
        Arc::clone(&log_fn),
    )
    .await
    {
        log_fn(format!("[Error] File Bridge ({src}): {err}"));
    }
}

async fn handle_host_file_connection_inner(
    stream: &mut TcpStream,
    src: SocketAddr,
    config: Arc<RwLock<AppConfig>>,
    bridge: Arc<FileBridgeState>,
    clip_state: Arc<ClipboardBridgeState>,
    log_fn: Arc<dyn Fn(String) + Send + Sync>,
) -> anyhow::Result<()> {
    let req: BridgeRequest = read_json_frame(stream).await?;
    let cfg = config.read().clone();
    let pw = cfg.host.password.clone().unwrap_or_default();
    let pw_req = !pw.is_empty();
    let ip_str = src.ip().to_string();

    // Check whitelist for Push; Pull validates transfer_id existence + optional password
    let (allowed, peer_label, pull_offer) = match &req {
        BridgeRequest::Push {
            screen_name,
            hostname,
            ..
        } => {
            let matched = cfg.host.clients.iter().find(|c| {
                c.enabled
                    && (c.host_or_ip.eq_ignore_ascii_case(&ip_str)
                        || c.host_or_ip.eq_ignore_ascii_case(hostname)
                        || c.name.eq_ignore_ascii_case(screen_name)
                        || c.host_or_ip == "*")
            });
            if let Some(wl) = matched {
                (true, wl.name.clone(), None)
            } else {
                (false, ip_str.clone(), None)
            }
        }
        BridgeRequest::Pull { transfer_id } => {
            if let Some(offer) = bridge.take_host_offer(*transfer_id) {
                (true, offer.client_name.clone(), Some(offer))
            } else {
                (false, ip_str.clone(), None)
            }
        }
    };

    if !allowed {
        let _ = write_json_frame(
            stream,
            &BridgeChallenge {
                accepted: false,
                reason: "Client not whitelisted or invalid transfer ID".into(),
                password_required: false,
                nonce: vec![],
            },
        )
        .await;
        anyhow::bail!("rejected file bridge request from {src}");
    }

    let mut nonce = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut nonce);
    write_json_frame(
        stream,
        &BridgeChallenge {
            accepted: true,
            reason: "OK".into(),
            password_required: pw_req,
            nonce: nonce.to_vec(),
        },
    )
    .await?;

    if pw_req {
        let reply: BridgeAuthReply = read_json_frame(stream).await?;
        let expected = compute_auth_digest(&nonce, &pw);
        if reply.digest.as_slice() != expected.as_slice() {
            let _ = write_json_frame(
                stream,
                &BridgeReady {
                    ok: false,
                    reason: "Invalid password".into(),
                    filename: String::new(),
                    size: 0,
                },
            )
            .await;
            anyhow::bail!("invalid password on file bridge from {src}");
        }
    }

    match req {
        BridgeRequest::Push {
            filename,
            size,
            drop_batch_id,
            drop_batch_total,
            ..
        } => {
            write_json_frame(
                stream,
                &BridgeReady {
                    ok: true,
                    reason: "READY".into(),
                    filename: filename.clone(),
                    size,
                },
            )
            .await?;

            let recv_dir = platform::default_receive_dir();
            let dest_path = unique_dest_path(&recv_dir, &filename);
            let rec_id = format!("rx-{:x}", rand::random::<u64>());

            bridge.upsert_transfer(TransferRecord {
                id: rec_id.clone(),
                direction: "RECV".into(),
                peer_name: peer_label.clone(),
                filename: filename.clone(),
                total_bytes: size,
                transferred_bytes: 0,
                speed_mbps: 0.0,
                status: "TRANSFERRING".into(),
                saved_path: None,
                error: None,
            });
            log_fn(format!(
                "FILE BRIDGE // RECEIVING '{filename}' ({} KB) FROM {peer_label}",
                size / 1024
            ));

            match recv_stream_to_file(stream, &dest_path, size, &rec_id, &bridge).await {
                Ok(()) => {
                    let saved = dest_path.display().to_string();
                    bridge.mark_done(&rec_id, Some(saved.clone()));
                    let _ = write_json_frame(
                        stream,
                        &BridgeFinish {
                            ok: true,
                            reason: "SHA-256 VERIFIED".into(),
                        },
                    )
                    .await;
                    log_fn(format!("FILE BRIDGE // VERIFIED & SAVED: {saved}"));

                    if let (Some(bid), Some(total)) = (drop_batch_id, drop_batch_total) {
                        if let Some(all_paths) =
                            clip_state.record_drop_file(bid, total as usize, dest_path)
                        {
                            let count = all_paths.len();
                            let (drop_hash, _) = clipboard::hash_file_drop_paths(&all_paths);
                            clip_state.remember_hash(drop_hash);
                            let ok = tokio::task::spawn_blocking(move || {
                                clipboard::write_os_clipboard_files(&all_paths)
                            })
                            .await
                            .unwrap_or(false);
                            if ok {
                                log_fn(format!(
                                    "Clipboard File-Drop <- {peer_label}: {count} file(s) ready to paste (Ctrl+V)"
                                ));
                            }
                        }
                    }
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&dest_path);
                    bridge.mark_error(&rec_id, e.to_string());
                    let _ = write_json_frame(
                        stream,
                        &BridgeFinish {
                            ok: false,
                            reason: e.to_string(),
                        },
                    )
                    .await;
                    return Err(e);
                }
            }
        }
        BridgeRequest::Pull { .. } => {
            let offer = pull_offer.expect("checked above");
            write_json_frame(
                stream,
                &BridgeReady {
                    ok: true,
                    reason: "STREAMING".into(),
                    filename: offer.filename.clone(),
                    size: offer.size,
                },
            )
            .await?;

            log_fn(format!(
                "FILE BRIDGE // STREAMING '{}' ({} KB) -> {}",
                offer.filename,
                offer.size / 1024,
                offer.client_name
            ));

            match send_file_to_stream(
                stream,
                &offer.file_path,
                offer.size,
                &offer.record_id,
                &bridge,
            )
            .await
            {
                Ok(()) => {
                    let fin: BridgeFinish = read_json_frame(stream).await?;
                    if fin.ok {
                        bridge.mark_done(&offer.record_id, None);
                        log_fn(format!(
                            "FILE BRIDGE // '{}' DELIVERED & VERIFIED BY {}",
                            offer.filename, offer.client_name
                        ));
                    } else {
                        bridge.mark_error(&offer.record_id, fin.reason.clone());
                        anyhow::bail!("client verification failed: {}", fin.reason);
                    }
                }
                Err(e) => {
                    bridge.mark_error(&offer.record_id, e.to_string());
                    return Err(e);
                }
            }
        }
    }

    Ok(())
}

/// Client pushes a local file directly to the Host over TCP `THFT`.
pub async fn client_push_file(
    server_ip: String,
    port: u16,
    password: Option<String>,
    screen_name: String,
    file_path: PathBuf,
    bridge: Arc<FileBridgeState>,
) -> anyhow::Result<String> {
    client_push_file_with_batch(server_ip, port, password, screen_name, file_path, bridge, None)
        .await
}

/// Client pushes a local file to the Host over TCP `THFT`, optionally tagging it as part of a
/// `CF_HDROP` clipboard file-drop batch `(batch_id, batch_total)`.
pub async fn client_push_file_with_batch(
    server_ip: String,
    port: u16,
    password: Option<String>,
    screen_name: String,
    file_path: PathBuf,
    bridge: Arc<FileBridgeState>,
    drop_batch: Option<(u64, u32)>,
) -> anyhow::Result<String> {
    let meta = tokio::fs::metadata(&file_path).await?;
    let size = meta.len();
    let filename = file_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file.bin".into());
    let local_hostname = hostname::get()
        .ok()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_else(|| screen_name.clone());

    let rec_id = format!("tx-{:x}", rand::random::<u64>());
    bridge.upsert_transfer(TransferRecord {
        id: rec_id.clone(),
        direction: "SEND".into(),
        peer_name: "HOST".into(),
        filename: filename.clone(),
        total_bytes: size,
        transferred_bytes: 0,
        speed_mbps: 0.0,
        status: "TRANSFERRING".into(),
        saved_path: None,
        error: None,
    });

    let res: anyhow::Result<()> = async {
        let mut stream = TcpStream::connect(format!("{}:{port}", server_ip.trim())).await?;
        let _ = stream.set_nodelay(true);
        stream.write_all(TCP_MAGIC_FILE).await?;

        write_json_frame(
            &mut stream,
            &BridgeRequest::Push {
                screen_name,
                hostname: local_hostname,
                filename: filename.clone(),
                size,
                drop_batch_id: drop_batch.map(|(id, _)| id),
                drop_batch_total: drop_batch.map(|(_, tot)| tot),
            },
        )
        .await?;

        let ch: BridgeChallenge = read_json_frame(&mut stream).await?;
        if !ch.accepted {
            anyhow::bail!("Host rejected transfer: {}", ch.reason);
        }
        if ch.password_required {
            let nonce: [u8; 32] = ch
                .nonce
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid challenge nonce"))?;
            let digest = compute_auth_digest(&nonce, password.as_deref().unwrap_or(""));
            write_json_frame(
                &mut stream,
                &BridgeAuthReply {
                    digest: digest.to_vec(),
                },
            )
            .await?;
        }

        let ready: BridgeReady = read_json_frame(&mut stream).await?;
        if !ready.ok {
            anyhow::bail!("Host not ready: {}", ready.reason);
        }

        send_file_to_stream(&mut stream, &file_path, size, &rec_id, &bridge).await?;
        let fin: BridgeFinish = read_json_frame(&mut stream).await?;
        if !fin.ok {
            anyhow::bail!("Host verification failed: {}", fin.reason);
        }
        Ok(())
    }
    .await;

    match res {
        Ok(()) => {
            bridge.mark_done(&rec_id, None);
            Ok(format!("Sent '{filename}' to Host (SHA-256 verified)"))
        }
        Err(e) => {
            bridge.mark_error(&rec_id, e.to_string());
            Err(e)
        }
    }
}

/// Client pulls an offered file from the Host over TCP `THFT` into `Downloads\tikusHub`.
pub async fn client_pull_file(
    server_ip: String,
    port: u16,
    password: Option<String>,
    transfer_id: u64,
    filename: String,
    size: u64,
    bridge: Arc<FileBridgeState>,
) -> anyhow::Result<PathBuf> {
    let rec_id = format!("rx-{transfer_id:x}");
    bridge.upsert_transfer(TransferRecord {
        id: rec_id.clone(),
        direction: "RECV".into(),
        peer_name: "HOST".into(),
        filename: filename.clone(),
        total_bytes: size,
        transferred_bytes: 0,
        speed_mbps: 0.0,
        status: "TRANSFERRING".into(),
        saved_path: None,
        error: None,
    });

    let recv_dir = platform::default_receive_dir();
    let dest_path = unique_dest_path(&recv_dir, &filename);

    let res: anyhow::Result<()> = async {
        let mut stream = TcpStream::connect(format!("{}:{port}", server_ip.trim())).await?;
        let _ = stream.set_nodelay(true);
        stream.write_all(TCP_MAGIC_FILE).await?;

        write_json_frame(&mut stream, &BridgeRequest::Pull { transfer_id }).await?;
        let ch: BridgeChallenge = read_json_frame(&mut stream).await?;
        if !ch.accepted {
            anyhow::bail!("Host rejected pull: {}", ch.reason);
        }
        if ch.password_required {
            let nonce: [u8; 32] = ch
                .nonce
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid challenge nonce"))?;
            let digest = compute_auth_digest(&nonce, password.as_deref().unwrap_or(""));
            write_json_frame(
                &mut stream,
                &BridgeAuthReply {
                    digest: digest.to_vec(),
                },
            )
            .await?;
        }

        let ready: BridgeReady = read_json_frame(&mut stream).await?;
        if !ready.ok {
            anyhow::bail!("Host not ready: {}", ready.reason);
        }

        match recv_stream_to_file(&mut stream, &dest_path, ready.size, &rec_id, &bridge).await {
            Ok(()) => {
                let _ = write_json_frame(
                    &mut stream,
                    &BridgeFinish {
                        ok: true,
                        reason: "SHA-256 VERIFIED".into(),
                    },
                )
                .await;
                Ok(())
            }
            Err(e) => {
                let _ = std::fs::remove_file(&dest_path);
                let _ = write_json_frame(
                    &mut stream,
                    &BridgeFinish {
                        ok: false,
                        reason: e.to_string(),
                    },
                )
                .await;
                Err(e)
            }
        }
    }
    .await;

    match res {
        Ok(()) => {
            bridge.mark_done(&rec_id, Some(dest_path.display().to_string()));
            Ok(dest_path)
        }
        Err(e) => {
            bridge.mark_error(&rec_id, e.to_string());
            Err(e)
        }
    }
}

async fn send_file_to_stream(
    stream: &mut TcpStream,
    file_path: &Path,
    total_size: u64,
    rec_id: &str,
    bridge: &FileBridgeState,
) -> anyhow::Result<()> {
    let mut file = File::open(file_path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut sent: u64 = 0;
    let started = Instant::now();
    let mut last_ui = Instant::now();

    while sent < total_size {
        let to_read = ((total_size - sent) as usize).min(CHUNK_SIZE);
        let n = file.read(&mut buf[..to_read]).await?;
        if n == 0 {
            anyhow::bail!("unexpected EOF reading source file");
        }
        hasher.update(&buf[..n]);
        stream.write_all(&buf[..n]).await?;
        sent += n as u64;

        if last_ui.elapsed().as_millis() >= 100 || sent == total_size {
            let secs = started.elapsed().as_secs_f64().max(0.001);
            let mbps = (sent as f64 / (1024.0 * 1024.0)) / secs;
            bridge.update_progress(rec_id, sent, mbps, "TRANSFERRING");
            last_ui = Instant::now();
        }
    }

    let digest: [u8; 32] = hasher.finalize().into();
    stream.write_all(&digest).await?;
    stream.flush().await?;
    Ok(())
}

async fn recv_stream_to_file(
    stream: &mut TcpStream,
    dest_path: &Path,
    total_size: u64,
    rec_id: &str,
    bridge: &FileBridgeState,
) -> anyhow::Result<()> {
    let mut file = File::create(dest_path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut received: u64 = 0;
    let started = Instant::now();
    let mut last_ui = Instant::now();

    while received < total_size {
        let want = ((total_size - received) as usize).min(CHUNK_SIZE);
        let n = stream.read(&mut buf[..want]).await?;
        if n == 0 {
            anyhow::bail!("connection closed before transfer completed");
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n]).await?;
        received += n as u64;

        if last_ui.elapsed().as_millis() >= 100 || received == total_size {
            let secs = started.elapsed().as_secs_f64().max(0.001);
            let mbps = (received as f64 / (1024.0 * 1024.0)) / secs;
            bridge.update_progress(rec_id, received, mbps, "TRANSFERRING");
            last_ui = Instant::now();
        }
    }

    file.flush().await?;
    let mut expected_digest = [0u8; 32];
    stream.read_exact(&mut expected_digest).await?;
    let actual_digest: [u8; 32] = hasher.finalize().into();
    if actual_digest != expected_digest {
        anyhow::bail!("SHA-256 checksum mismatch");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WhitelistedClient;
    use tokio::net::TcpListener;

    #[test]
    fn filename_sanitization_strips_traversal() {
        assert_eq!(sanitize_filename("../../evil:file?.txt"), "evil_file_.txt");
        assert_eq!(sanitize_filename("normal-video.mp4"), "normal-video.mp4");
    }

    #[tokio::test]
    async fn tcp_file_push_streams_and_verifies_sha256() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let mut cfg = AppConfig::default();
        cfg.host.password = Some("secret-bridge".into());
        cfg.host.clients.push(WhitelistedClient {
            id: "c-test".into(),
            name: "TestClient".into(),
            host_or_ip: "127.0.0.1".into(),
            x: 0.0,
            y: 0.0,
            width: 1920,
            height: 1080,
            dead_corner_px: None,
            enabled: true,
            mouse_sensitivity: 1.6,
            mouse_acceleration: 0.35,
            mouse_smoothing: 0.0,
            scroll_sensitivity: 1.0,
        });
        let shared_cfg = Arc::new(RwLock::new(cfg));
        let host_bridge = Arc::new(FileBridgeState::new());
        let client_bridge = Arc::new(FileBridgeState::new());

        let hb_srv = Arc::clone(&host_bridge);
        let cfg_srv = Arc::clone(&shared_cfg);
        let clip_srv = Arc::new(ClipboardBridgeState::new());
        let srv_task = tokio::spawn(async move {
            let (mut stream, src) = listener.accept().await.unwrap();
            let mut magic = [0u8; 4];
            stream.read_exact(&mut magic).await.unwrap();
            assert_eq!(&magic, TCP_MAGIC_FILE);
            handle_host_file_connection(stream, src, cfg_srv, hb_srv, clip_srv, Arc::new(|_| {}))
                .await;
        });

        // Create 150 KB test payload spanning multiple 64 KB chunks
        let tmp_src = std::env::temp_dir().join(format!("tikushub_test_{}.bin", rand::random::<u32>()));
        let payload: Vec<u8> = (0..(150 * 1024)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&tmp_src, &payload).unwrap();

        let msg = client_push_file(
            "127.0.0.1".into(),
            port,
            Some("secret-bridge".into()),
            "TestClient".into(),
            tmp_src.clone(),
            Arc::clone(&client_bridge),
        )
        .await
        .unwrap();
        assert!(msg.contains("SHA-256 verified"));

        srv_task.await.unwrap();
        let _ = std::fs::remove_file(&tmp_src);

        let host_recs = host_bridge.list_transfers();
        assert_eq!(host_recs.len(), 1);
        assert_eq!(host_recs[0].status, "VERIFIED");
        if let Some(saved) = &host_recs[0].saved_path {
            let read_back = std::fs::read(saved).unwrap();
            assert_eq!(read_back, payload);
            let _ = std::fs::remove_file(saved);
        }
    }
}

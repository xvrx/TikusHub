use crate::clipboard::{
    self, ClipboardBridgeState, ClipboardBundle, ClipboardEntry, ClipboardSnapshot,
    MAX_CLIPBOARD_DROP_FILES, MAX_CLIPBOARD_DROP_TOTAL_BYTES, MIME_TEXT_UTF8, TCP_MAGIC_CLIP,
};
use crate::config::{save_config, AppConfig};
use crate::file_bridge::{self, FileBridgeState, TCP_MAGIC_FILE, TCP_MAGIC_KVM};
use crate::geometry::{check_host_edge_transition, Edge};
use crate::platform::{self, CapturedInput};
use crate::protocol::{compute_auth_digest, Packet, PacketPayload};
use crate::reliable::ReliableTracker;
use parking_lot::RwLock;
use rand::RngCore;
use serde::Serialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::mpsc;

const MAX_TCP_KVM_FRAME: usize = 128 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct ConnectedClientInfo {
    pub client_id: String,
    pub screen_name: String,
    pub addr: String,
    pub width: u32,
    pub height: u32,
    pub rtt_ms: u32,
    pub transport: String, // "UDP" | "TCP"
}

#[derive(Debug, Clone, Serialize)]
pub struct HostStatus {
    pub running: bool,
    pub port: u16,
    pub active_screen: String,
    pub cursor_locked: bool,
    pub packets_per_sec: u32,
    pub connected_clients: Vec<ConnectedClientInfo>,
    pub logs: Vec<String>,
}

struct ClientSession {
    client_id: String,
    addr: SocketAddr,
    screen_name: String,
    width: u32,
    height: u32,
    rtt_ms: u32,
    is_tcp: bool,
    last_seen: Instant,
    authenticated: bool,
    pending_nonce: [u8; 32],
    session_id: u32,
}

struct ActiveRemoteState {
    client_id: String,
    addr: SocketAddr,
    entry_edge: Edge,
    vx: f64,
    vy: f64,
    width: i32,
    height: i32,
    smooth_dx: f64,
    smooth_dy: f64,
    last_move_at: Instant,
}

enum HostCmd {
    Stop,
    SendFileOffer {
        client_id: String,
        transfer_id: u64,
        filename: String,
        size: u64,
    },
}

struct TcpInboundMsg {
    src: SocketAddr,
    pkt: Packet,
}

pub fn transform_mouse_delta(
    dx: i32,
    dy: i32,
    dt_ms: f64,
    sensitivity: f64,
    acceleration: f64,
    smoothing: f64,
    smooth_dx: &mut f64,
    smooth_dy: &mut f64,
) -> (f64, f64) {
    let sm = smoothing.clamp(0.0, 0.85);
    let (fx, fy) = if sm > 0.001 {
        let alpha = 1.0 - sm;
        *smooth_dx = alpha * (dx as f64) + sm * (*smooth_dx);
        *smooth_dy = alpha * (dy as f64) + sm * (*smooth_dy);
        (*smooth_dx, *smooth_dy)
    } else {
        *smooth_dx = dx as f64;
        *smooth_dy = dy as f64;
        (dx as f64, dy as f64)
    };

    let sens = sensitivity.clamp(0.2, 6.0);
    let accel = acceleration.clamp(0.0, 3.0);
    let accel_mult = if accel > 0.001 {
        let dist = (fx * fx + fy * fy).sqrt();
        let speed = dist / dt_ms.clamp(1.0, 50.0);
        1.0 + (accel * speed.powf(0.65)).min(3.5)
    } else {
        1.0
    };

    let gain = sens * accel_mult;
    (fx * gain, fy * gain)
}

pub struct HostEngine {
    running: Arc<AtomicBool>,
    cursor_locked: Arc<AtomicBool>,
    packets_per_sec: Arc<AtomicU32>,
    status_logs: Arc<RwLock<Vec<String>>>,
    sessions: Arc<RwLock<HashMap<SocketAddr, ClientSession>>>,
    active_remote: Arc<RwLock<Option<ActiveRemoteState>>>,
    seq: Arc<AtomicU32>,
    cmd_tx: Arc<RwLock<Option<mpsc::Sender<HostCmd>>>>,
}

impl HostEngine {
    pub fn new() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            cursor_locked: Arc::new(AtomicBool::new(false)),
            packets_per_sec: Arc::new(AtomicU32::new(0)),
            status_logs: Arc::new(RwLock::new(Vec::new())),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            active_remote: Arc::new(RwLock::new(None)),
            seq: Arc::new(AtomicU32::new(1)),
            cmd_tx: Arc::new(RwLock::new(None)),
        }
    }

    pub fn toggle_cursor_lock(&self) -> bool {
        let prev = self.cursor_locked.fetch_xor(true, Ordering::SeqCst);
        let now_locked = !prev;
        self.log(if now_locked {
            "Cursor locked to current screen"
        } else {
            "Cursor unlocked"
        });
        now_locked
    }

    pub fn log(&self, msg: impl Into<String>) {
        let line = msg.into();
        let mut logs = self.status_logs.write();
        logs.push(line);
        if logs.len() > 140 {
            let drain = logs.len() - 140;
            logs.drain(0..drain);
        }
    }

    pub fn status(&self, port: u16) -> HostStatus {
        let active_screen = self
            .active_remote
            .read()
            .as_ref()
            .map(|r| r.client_id.clone())
            .unwrap_or_else(|| "Host".to_string());

        let connected_clients = self
            .sessions
            .read()
            .values()
            .filter(|s| s.authenticated)
            .map(|s| ConnectedClientInfo {
                client_id: s.client_id.clone(),
                screen_name: s.screen_name.clone(),
                addr: s.addr.to_string(),
                width: s.width,
                height: s.height,
                rtt_ms: s.rtt_ms,
                transport: if s.is_tcp { "TCP".into() } else { "UDP".into() },
            })
            .collect();

        HostStatus {
            running: self.running.load(Ordering::SeqCst),
            port,
            active_screen,
            cursor_locked: self.cursor_locked.load(Ordering::SeqCst),
            packets_per_sec: self.packets_per_sec.load(Ordering::Relaxed),
            connected_clients,
            logs: self.status_logs.read().clone(),
        }
    }

    /// Initiates a Host -> Client file transfer over the TCP File Transfer Bridge.
    pub async fn offer_file_to_client(
        &self,
        client_id: String,
        file_path: PathBuf,
        bridge: Arc<FileBridgeState>,
    ) -> anyhow::Result<String> {
        let client_name = {
            let guard = self.sessions.read();
            guard
                .values()
                .find(|s| s.authenticated && s.client_id == client_id)
                .map(|s| s.screen_name.clone())
        }
        .ok_or_else(|| anyhow::anyhow!("Selected client is not currently connected"))?;

        let offer = bridge.register_host_offer(client_id.clone(), client_name.clone(), file_path)?;
        let tx = self
            .cmd_tx
            .read()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Host server is not running"))?;

        tx.send(HostCmd::SendFileOffer {
            client_id,
            transfer_id: offer.transfer_id,
            filename: offer.filename.clone(),
            size: offer.size,
        })
        .await
        .map_err(|_| anyhow::anyhow!("Failed to send file offer to host loop"))?;

        self.log(format!(
            "File Bridge: Offered '{}' ({} KB) to {}",
            offer.filename,
            offer.size / 1024,
            client_name
        ));
        Ok(format!("Offered '{}' to {}", offer.filename, client_name))
    }

    pub async fn start(
        &self,
        config: Arc<RwLock<AppConfig>>,
        bridge: Arc<FileBridgeState>,
        clip_bridge: Arc<ClipboardBridgeState>,
    ) -> anyhow::Result<()> {
        if self.running.load(Ordering::SeqCst) {
            self.log("[Info] Host server is already running.");
            return Ok(());
        }

        let port = config.read().host.port;
        if port == 0 {
            let msg = "Invalid port 0. Please choose a valid port between 1 and 65535.";
            self.log(format!("[Error] {msg}"));
            anyhow::bail!("{msg}");
        }

        let bind_addr = format!("0.0.0.0:{port}");
        let udp_socket = match UdpSocket::bind(&bind_addr).await {
            Ok(sock) => Arc::new(sock),
            Err(e) => {
                let reason = format_bind_error("UDP", port, &e);
                self.log(format!("[Error] {reason}"));
                anyhow::bail!("{reason}");
            }
        };

        let tcp_listener = match TcpListener::bind(&bind_addr).await {
            Ok(l) => l,
            Err(e) => {
                let reason = format_bind_error("TCP", port, &e);
                self.log(format!("[Error] {reason}"));
                anyhow::bail!("{reason}");
            }
        };

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<HostCmd>(16);

        let (input_tx, mut input_rx) = mpsc::unbounded_channel::<CapturedInput>();
        let (panic_tx, mut panic_rx) = mpsc::unbounded_channel::<()>();
        let (lock_tx, mut lock_rx) = mpsc::unbounded_channel::<()>();
        let (clip_snap_tx, mut clip_snap_rx) = mpsc::unbounded_channel::<ClipboardSnapshot>();
        let (clip_bcast_tx, mut clip_bcast_rx) =
            mpsc::unbounded_channel::<(Option<SocketAddr>, u64, u32, [u8; 32])>();
        let (tcp_in_tx, mut tcp_in_rx) = mpsc::unbounded_channel::<TcpInboundMsg>();

        let last_clip_seq = Arc::new(AtomicU32::new(platform::get_clipboard_sequence()));

        let tcp_peers: Arc<RwLock<HashMap<SocketAddr, mpsc::UnboundedSender<Vec<u8>>>>> =
            Arc::new(RwLock::new(HashMap::new()));

        let capture = match platform::start_capture(
            move |ev| {
                let _ = input_tx.send(ev);
            },
            move || {
                let _ = panic_tx.send(());
            },
            move || {
                let _ = lock_tx.send(());
            },
        ) {
            Ok(c) => Arc::new(c),
            Err(e) => {
                let msg = format!("Failed to start input capture hook: {e}");
                self.log(format!("[Error] {msg}"));
                anyhow::bail!("{msg}");
            }
        };

        *self.cmd_tx.write() = Some(cmd_tx);
        self.running.store(true, Ordering::SeqCst);
        self.log(format!(
            "Host listening on {bind_addr} (UDP + TCP KVM & File Bridge)"
        ));

        let running = Arc::clone(&self.running);
        let cursor_locked = Arc::clone(&self.cursor_locked);
        let pps_metric = Arc::clone(&self.packets_per_sec);
        let sessions = Arc::clone(&self.sessions);
        let active_remote = Arc::clone(&self.active_remote);
        let seq = Arc::clone(&self.seq);
        let logs = Arc::clone(&self.status_logs);

        let push_log_arc: Arc<dyn Fn(String) + Send + Sync> = {
            let logs_c = Arc::clone(&logs);
            Arc::new(move |msg: String| {
                let mut l = logs_c.write();
                l.push(msg);
                if l.len() > 140 {
                    let drain = l.len() - 140;
                    l.drain(0..drain);
                }
            })
        };

        // Spawn TCP acceptor (multiplexes THKV KVM, THFT File Bridge, and THCB Rich Clipboard on the SAME port!)
        let tcp_running = Arc::clone(&running);
        let tcp_peers_acc = Arc::clone(&tcp_peers);
        let tcp_cfg = Arc::clone(&config);
        let tcp_bridge = Arc::clone(&bridge);
        let tcp_clip_bridge = Arc::clone(&clip_bridge);
        let tcp_clip_seq = Arc::clone(&last_clip_seq);
        let tcp_clip_bcast = clip_bcast_tx.clone();
        let tcp_log = Arc::clone(&push_log_arc);
        let tcp_accept_handle = tokio::spawn(async move {
            while tcp_running.load(Ordering::SeqCst) {
                let Ok((mut stream, src)) = tcp_listener.accept().await else {
                    break;
                };
                let _ = stream.set_nodelay(true);
                let peers_ref = Arc::clone(&tcp_peers_acc);
                let in_tx = tcp_in_tx.clone();
                let cfg_c = Arc::clone(&tcp_cfg);
                let bridge_c = Arc::clone(&tcp_bridge);
                let clip_c = Arc::clone(&tcp_clip_bridge);
                let seq_c = Arc::clone(&tcp_clip_seq);
                let bcast_c = tcp_clip_bcast.clone();
                let log_c = Arc::clone(&tcp_log);

                tokio::spawn(async move {
                    let mut magic = [0u8; 4];
                    if stream.read_exact(&mut magic).await.is_err() {
                        return;
                    }
                    if &magic == TCP_MAGIC_FILE {
                        file_bridge::handle_host_file_connection(
                            stream, src, cfg_c, bridge_c, clip_c, log_c,
                        )
                        .await;
                    } else if &magic == TCP_MAGIC_CLIP {
                        let on_recv: clipboard::OnHostClipReceived = Arc::new(move |from, stored| {
                            seq_c.store(platform::get_clipboard_sequence(), Ordering::Relaxed);
                            let _ = bcast_c.send((
                                Some(from),
                                stored.clip_id,
                                stored.wire_bytes.len() as u32,
                                stored.sha256,
                            ));
                        });
                        clipboard::handle_host_clip_connection(
                            stream, src, cfg_c, clip_c, log_c, on_recv,
                        )
                        .await;
                    } else if &magic == TCP_MAGIC_KVM {
                        let (mut reader, mut writer) = stream.into_split();
                        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
                        peers_ref.write().insert(src, out_tx);

                        let writer_task = tokio::spawn(async move {
                            while let Some(payload) = out_rx.recv().await {
                                let len = (payload.len() as u32).to_le_bytes();
                                if writer.write_all(&len).await.is_err()
                                    || writer.write_all(&payload).await.is_err()
                                {
                                    break;
                                }
                            }
                        });

                        let mut len_buf = [0u8; 4];
                        loop {
                            if reader.read_exact(&mut len_buf).await.is_err() {
                                break;
                            }
                            let len = u32::from_le_bytes(len_buf) as usize;
                            if len == 0 || len > MAX_TCP_KVM_FRAME {
                                break;
                            }
                            let mut pbuf = vec![0u8; len];
                            if reader.read_exact(&mut pbuf).await.is_err() {
                                break;
                            }
                            if let Ok(pkt) = Packet::decode(&pbuf) {
                                let _ = in_tx.send(TcpInboundMsg { src, pkt });
                            }
                        }

                        writer_task.abort();
                        peers_ref.write().remove(&src);
                        let _ = in_tx.send(TcpInboundMsg {
                            src,
                            pkt: Packet::new(0, false, PacketPayload::Disconnect),
                        });
                    }
                });
            }
        });

        let push_log = Arc::clone(&push_log_arc);

        tokio::spawn(async move {
            let mut buf = vec![0u8; 64 * 1024];
            let mut ping_interval = tokio::time::interval(Duration::from_secs(2));
            let mut retransmit_interval = tokio::time::interval(Duration::from_millis(35));
            let mut clip_interval = tokio::time::interval(Duration::from_millis(250));
            let mut pps_interval = tokio::time::interval(Duration::from_secs(1));
            let mut pkt_counter: u32 = 0;

            let mut reliable = ReliableTracker::new();
            let mut edge_dwell_start: Option<(String, Instant)> = None;
            let mut pending_input: Option<CapturedInput> = None;
            let mut pending_file_drop: Option<(Vec<PathBuf>, [u8; 32], u64)> = None;
            let mut clip_poll_ticks: u32 = 0;
            let mut last_uipi_warn: Option<Instant> = None;

            async fn send_pkt(
                udp_socket: &UdpSocket,
                tcp_peers: &RwLock<HashMap<SocketAddr, mpsc::UnboundedSender<Vec<u8>>>>,
                reliable: &mut ReliableTracker,
                seq_gen: &AtomicU32,
                dest: SocketAddr,
                is_reliable: bool,
                payload: PacketPayload,
                pkt_counter: &mut u32,
            ) {
                let s = seq_gen.fetch_add(1, Ordering::Relaxed);
                let pkt = Packet::new(s, is_reliable, payload);
                let bytes = pkt.encode();
                *pkt_counter = pkt_counter.saturating_add(1);

                let tcp_tx = tcp_peers.read().get(&dest).cloned();
                if let Some(tx) = tcp_tx {
                    let _ = tx.send(bytes);
                } else {
                    let _ = udp_socket.send_to(&bytes, dest).await;
                    if is_reliable {
                        reliable.track_sent(dest, s, bytes);
                    }
                }
            }

            // Shared packet handler for both UDP and TCP KVM peers
            macro_rules! handle_incoming_packet {
                ($src:expr, $pkt:expr, $is_tcp:expr) => {{
                    let src = $src;
                    let pkt = $pkt;
                    let is_tcp = $is_tcp;
                    pkt_counter = pkt_counter.saturating_add(1);
                    let mut skip = false;
                    if !is_tcp && pkt.reliable {
                        let ack = Packet::new(0, false, PacketPayload::Ack { acked_seq: pkt.seq });
                        let _ = udp_socket.send_to(&ack.encode(), src).await;
                        if reliable.is_duplicate_reliable(src, pkt.seq) {
                            skip = true;
                        }
                    }
                    if !skip {
                        match pkt.payload {
                            PacketPayload::Ack { acked_seq } => {
                                reliable.on_ack(src, acked_seq);
                            }
                            PacketPayload::Hello { screen_name, hostname, width, height } => {
                                let cfg = config.read().clone();
                                let ip_str = src.ip().to_string();
                                let matched = cfg.host.clients.iter().find(|c| {
                                    c.enabled
                                        && (c.host_or_ip.eq_ignore_ascii_case(&ip_str)
                                            || c.host_or_ip.eq_ignore_ascii_case(&hostname)
                                            || c.name.eq_ignore_ascii_case(&screen_name)
                                            || c.host_or_ip == "*")
                                });

                                if let Some(wl) = matched {
                                    {
                                        let mut cfg_w = config.write();
                                        if let Some(c) = cfg_w.host.clients.iter_mut().find(|c| c.id == wl.id) {
                                            c.width = width.max(640);
                                            c.height = height.max(480);
                                        }
                                        let _ = save_config(&cfg_w);
                                    }

                                    let mut nonce = [0u8; 32];
                                    let reused_nonce = sessions
                                        .read()
                                        .get(&src)
                                        .filter(|s| {
                                            !s.authenticated
                                                && s.last_seen.elapsed() < Duration::from_millis(1500)
                                        })
                                        .map(|s| s.pending_nonce);
                                    if let Some(prev_nonce) = reused_nonce {
                                        nonce = prev_nonce;
                                    } else {
                                        rand::thread_rng().fill_bytes(&mut nonce);
                                    }
                                    let pw_req = cfg
                                        .host
                                        .password
                                        .as_ref()
                                        .map(|p| !p.is_empty())
                                        .unwrap_or(false);
                                    let sid = rand::random::<u32>();

                                    sessions.write().insert(
                                        src,
                                        ClientSession {
                                            client_id: wl.id.clone(),
                                            addr: src,
                                            screen_name: screen_name.clone(),
                                            width: width.max(640),
                                            height: height.max(480),
                                            rtt_ms: 0,
                                            is_tcp,
                                            last_seen: Instant::now(),
                                            authenticated: !pw_req,
                                            pending_nonce: nonce,
                                            session_id: sid,
                                        },
                                    );

                                    let proto_tag = if is_tcp { "TCP" } else { "UDP" };
                                    if pw_req {
                                        send_pkt(
                                            &udp_socket,
                                            &tcp_peers,
                                            &mut reliable,
                                            &seq,
                                            src,
                                            true,
                                            PacketPayload::AuthChallenge {
                                                nonce,
                                                password_required: true,
                                            },
                                            &mut pkt_counter,
                                        )
                                        .await;
                                    } else {
                                        // Clean up any prior session for this same whitelisted client
                                        // (e.g. pre-login standby agent handing off to user GUI).
                                        let replaced_addrs: Vec<SocketAddr> = {
                                            let mut map = sessions.write();
                                            let stale: Vec<SocketAddr> = map
                                                .iter()
                                                .filter(|(&a, s)| a != src && s.client_id == wl.id)
                                                .map(|(&a, _)| a)
                                                .collect();
                                            for a in &stale {
                                                map.remove(a);
                                            }
                                            stale
                                        };
                                        for old_addr in &replaced_addrs {
                                            reliable.clear_peer(*old_addr);
                                            tcp_peers.write().remove(old_addr);
                                        }
                                        let handoff_norm = {
                                            let mut rem = active_remote.write();
                                            if let Some(r) = rem.as_mut() {
                                                if r.client_id == wl.id && r.addr != src {
                                                    r.addr = src;
                                                    let nx = (r.vx / (r.width.max(1) as f64)).clamp(0.0, 1.0) as f32;
                                                    let ny = (r.vy / (r.height.max(1) as f64)).clamp(0.0, 1.0) as f32;
                                                    Some((nx, ny))
                                                } else {
                                                    None
                                                }
                                            } else {
                                                None
                                            }
                                        };

                                        send_pkt(
                                            &udp_socket,
                                            &tcp_peers,
                                            &mut reliable,
                                            &seq,
                                            src,
                                            true,
                                            PacketPayload::HelloAck {
                                                accepted: true,
                                                reason: format!("Connected ({proto_tag})"),
                                                session_id: sid,
                                            },
                                            &mut pkt_counter,
                                        )
                                        .await;
                                        if let Some((nx, ny)) = handoff_norm {
                                            send_pkt(
                                                &udp_socket,
                                                &tcp_peers,
                                                &mut reliable,
                                                &seq,
                                                src,
                                                true,
                                                PacketPayload::ScreenEnter {
                                                    norm_x: nx,
                                                    norm_y: ny,
                                                },
                                                &mut pkt_counter,
                                            )
                                            .await;
                                            push_log(format!(
                                                "HANDOFF // '{screen_name}' ACTIVE SESSION TRANSFERRED TO {src}"
                                            ));
                                        }
                                        push_log(format!(
                                            "{proto_tag} // {src} // CLIENT '{screen_name}' ({width}x{height}) CONNECTED"
                                        ));
                                    }
                                } else {
                                    send_pkt(
                                        &udp_socket,
                                        &tcp_peers,
                                        &mut reliable,
                                        &seq,
                                        src,
                                        true,
                                        PacketPayload::HelloAck {
                                            accepted: false,
                                            reason: format!(
                                                "IP/Hostname '{ip_str}' / '{hostname}' not whitelisted"
                                            ),
                                            session_id: 0,
                                        },
                                        &mut pkt_counter,
                                    )
                                    .await;
                                    push_log(format!(
                                        "REJECTED NON-WHITELISTED CLIENT {src} ({hostname})"
                                    ));
                                }
                            }
                            PacketPayload::AuthResponse { digest } => {
                                let pw = config.read().host.password.clone().unwrap_or_default();
                                let mut reply_payload = None;
                                let mut authed_client: Option<(String, String)> = None;
                                if let Some(sess) = sessions.write().get_mut(&src) {
                                    let expected = compute_auth_digest(&sess.pending_nonce, &pw);
                                    if digest == expected {
                                        sess.authenticated = true;
                                        sess.last_seen = Instant::now();
                                        let proto_tag = if sess.is_tcp { "TCP" } else { "UDP" };
                                        authed_client = Some((
                                            sess.client_id.clone(),
                                            sess.screen_name.clone(),
                                        ));
                                        reply_payload = Some(PacketPayload::HelloAck {
                                            accepted: true,
                                            reason: format!("Authenticated ({proto_tag})"),
                                            session_id: sess.session_id,
                                        });
                                        push_log(format!(
                                            "{proto_tag} // {src} // CLIENT '{}' AUTHENTICATED",
                                            sess.screen_name
                                        ));
                                    } else {
                                        reply_payload = Some(PacketPayload::HelloAck {
                                            accepted: false,
                                            reason: "Invalid password".into(),
                                            session_id: 0,
                                        });
                                    }
                                }
                                let mut handoff_info: Option<(String, f32, f32)> = None;
                                if let Some((cid, sname)) = authed_client {
                                    let replaced_addrs: Vec<SocketAddr> = {
                                        let mut map = sessions.write();
                                        let stale: Vec<SocketAddr> = map
                                            .iter()
                                            .filter(|(&a, s)| a != src && s.client_id == cid)
                                            .map(|(&a, _)| a)
                                            .collect();
                                        for a in &stale {
                                            map.remove(a);
                                        }
                                        stale
                                    };
                                    for old_addr in &replaced_addrs {
                                        reliable.clear_peer(*old_addr);
                                        tcp_peers.write().remove(old_addr);
                                    }
                                    let mut rem = active_remote.write();
                                    if let Some(r) = rem.as_mut() {
                                        if r.client_id == cid && r.addr != src {
                                            r.addr = src;
                                            let nx = (r.vx / (r.width.max(1) as f64)).clamp(0.0, 1.0) as f32;
                                            let ny = (r.vy / (r.height.max(1) as f64)).clamp(0.0, 1.0) as f32;
                                            handoff_info = Some((sname, nx, ny));
                                        }
                                    }
                                }
                                if let Some(p) = reply_payload {
                                    send_pkt(&udp_socket, &tcp_peers, &mut reliable, &seq, src, true, p, &mut pkt_counter).await;
                                }
                                if let Some((sname, nx, ny)) = handoff_info {
                                    send_pkt(
                                        &udp_socket,
                                        &tcp_peers,
                                        &mut reliable,
                                        &seq,
                                        src,
                                        true,
                                        PacketPayload::ScreenEnter {
                                            norm_x: nx,
                                            norm_y: ny,
                                        },
                                        &mut pkt_counter,
                                    )
                                    .await;
                                    push_log(format!(
                                        "HANDOFF // '{sname}' ACTIVE SESSION TRANSFERRED TO {src}"
                                    ));
                                }
                            }
                            PacketPayload::ScreenResolution { width, height } => {
                                let w = width.max(640);
                                let h = height.max(480);
                                let mut updated_info = None;
                                if let Some(sess) = sessions.write().get_mut(&src) {
                                    if sess.authenticated {
                                        sess.width = w;
                                        sess.height = h;
                                        sess.last_seen = Instant::now();
                                        updated_info = Some((sess.client_id.clone(), sess.screen_name.clone()));
                                    }
                                }
                                if let Some((cid, sname)) = updated_info {
                                    if let Some(rem) = active_remote.write().as_mut() {
                                        if rem.client_id == cid {
                                            rem.width = w as i32;
                                            rem.height = h as i32;
                                            rem.vx = rem.vx.clamp(0.0, (rem.width - 1).max(1) as f64);
                                            rem.vy = rem.vy.clamp(0.0, (rem.height - 1).max(1) as f64);
                                        }
                                    }
                                    {
                                        let mut cfg_w = config.write();
                                        if let Some(c) = cfg_w.host.clients.iter_mut().find(|c| c.id == cid) {
                                            c.width = w;
                                            c.height = h;
                                        }
                                        let _ = save_config(&cfg_w);
                                    }
                                    push_log(format!(
                                        "RESOLUTION SYNC // '{sname}' UPDATED TO {w}x{h}"
                                    ));
                                }
                            }
                            PacketPayload::Pong { timestamp_ms } => {
                                let now_ms = now_millis();
                                if let Some(sess) = sessions.write().get_mut(&src) {
                                    sess.last_seen = Instant::now();
                                    sess.rtt_ms = now_ms.saturating_sub(timestamp_ms) as u32;
                                }
                            }
                            PacketPayload::ClipboardText { text } => {
                                if config.read().host.clipboard_sync && !text.is_empty() {
                                    let bundle = ClipboardBundle {
                                        entries: vec![ClipboardEntry {
                                            mime: MIME_TEXT_UTF8.into(),
                                            data: text.into_bytes(),
                                        }],
                                    };
                                    let hash = bundle.sha256();
                                    if !clip_bridge.is_known_hash(&hash) {
                                        clip_bridge.remember_hash(hash);
                                        let seq_ref = Arc::clone(&last_clip_seq);
                                        tokio::task::spawn_blocking(move || {
                                            if clipboard::write_os_clipboard_bundle(&bundle) {
                                                seq_ref.store(
                                                    platform::get_clipboard_sequence(),
                                                    Ordering::Relaxed,
                                                );
                                            }
                                        });
                                    }
                                }
                            }
                            PacketPayload::Disconnect => {
                                reliable.clear_peer(src);
                                if let Some(sess) = sessions.write().remove(&src) {
                                    push_log(format!("CLIENT '{}' DISCONNECTED", sess.screen_name));
                                }
                                let mut rem = active_remote.write();
                                if rem.as_ref().map(|r| r.addr == src).unwrap_or(false) {
                                    *rem = None;
                                    capture.set_remote_active(false);
                                    push_log("ACTIVE CLIENT DISCONNECTED // RETURNED CONTROL -> HOST".into());
                                }
                            }
                            _ => {}
                        }
                    }
                }};
            }

            loop {
                if let Some(ev) = pending_input.take() {
                    let is_remote = active_remote.read().is_some();
                    if is_remote {
                        let target = active_remote
                            .read()
                            .as_ref()
                            .map(|r| (r.addr, r.client_id.clone()));
                        if let Some((addr, cid)) = target {
                            match ev {
                                CapturedInput::MouseButton { button, pressed } => {
                                    send_pkt(
                                        &udp_socket,
                                        &tcp_peers,
                                        &mut reliable,
                                        &seq,
                                        addr,
                                        true,
                                        PacketPayload::MouseButton { button, pressed },
                                        &mut pkt_counter,
                                    )
                                    .await;
                                }
                                CapturedInput::MouseScroll { dx, dy } => {
                                    let s_mult = config
                                        .read()
                                        .host
                                        .clients
                                        .iter()
                                        .find(|c| c.id == cid)
                                        .map(|c| c.scroll_sensitivity)
                                        .unwrap_or(1.0);
                                    let sdx = (dx as f64 * s_mult).round() as i32;
                                    let sdy = (dy as f64 * s_mult).round() as i32;
                                    send_pkt(
                                        &udp_socket,
                                        &tcp_peers,
                                        &mut reliable,
                                        &seq,
                                        addr,
                                        false,
                                        PacketPayload::MouseScroll { dx: sdx, dy: sdy },
                                        &mut pkt_counter,
                                    )
                                    .await;
                                }
                                CapturedInput::Key { key, pressed } => {
                                    send_pkt(
                                        &udp_socket,
                                        &tcp_peers,
                                        &mut reliable,
                                        &seq,
                                        addr,
                                        true,
                                        PacketPayload::KeyEvent { key, pressed },
                                        &mut pkt_counter,
                                    )
                                    .await;
                                }
                                CapturedInput::EdgeProbe { .. } | CapturedInput::RawDelta { .. } => {}
                            }
                        }
                    } else if let CapturedInput::Key { key, pressed } = ev {
                        let _ = platform::inject_key(key, pressed);
                    }
                    continue;
                }

                tokio::select! {
                    biased;

                    Some(cmd) = cmd_rx.recv() => {
                        match cmd {
                            HostCmd::Stop => {
                                let addrs: Vec<SocketAddr> = sessions.read().keys().copied().collect();
                                for addr in addrs {
                                    send_pkt(
                                        &udp_socket,
                                        &tcp_peers,
                                        &mut reliable,
                                        &seq,
                                        addr,
                                        false,
                                        PacketPayload::Disconnect,
                                        &mut pkt_counter,
                                    )
                                    .await;
                                }
                                break;
                            }
                            HostCmd::SendFileOffer { client_id, transfer_id, filename, size } => {
                                let target_addr = sessions
                                    .read()
                                    .values()
                                    .find(|s| s.authenticated && s.client_id == client_id)
                                    .map(|s| s.addr);
                                if let Some(addr) = target_addr {
                                    send_pkt(
                                        &udp_socket,
                                        &tcp_peers,
                                        &mut reliable,
                                        &seq,
                                        addr,
                                        true,
                                        PacketPayload::FileOffer {
                                            transfer_id,
                                            filename,
                                            size,
                                        },
                                        &mut pkt_counter,
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                    _ = panic_rx.recv() => {
                        cursor_locked.store(false, Ordering::SeqCst);
                        let rem = active_remote.write().take();
                        if let Some(rem) = rem {
                            capture.set_remote_active(false);
                            let b = platform::get_virtual_screen_bounds();
                            platform::move_cursor_abs(b.x + b.width as i32 / 2, b.y + b.height as i32 / 2);
                            send_pkt(&udp_socket, &tcp_peers, &mut reliable, &seq, rem.addr, true, PacketPayload::ScreenLeave, &mut pkt_counter).await;
                            push_log("PANIC HOTKEY (CTRL+ALT+HOME) // RETURNED CONTROL -> HOST".into());
                        }
                    }
                    _ = lock_rx.recv() => {
                        let prev = cursor_locked.fetch_xor(true, Ordering::SeqCst);
                        push_log(if !prev {
                            "SCROLLLOCK // CURSOR LOCKED TO ACTIVE SCREEN".into()
                        } else {
                            "SCROLLLOCK // CURSOR UNLOCKED".into()
                        });
                    }
                    Some(ev) = input_rx.recv() => {
                        let is_remote = active_remote.read().is_some();
                        if !is_remote {
                            match ev {
                                CapturedInput::EdgeProbe { x, y } => {
                                    if cursor_locked.load(Ordering::SeqCst) {
                                        continue;
                                    }
                                    let cfg = config.read().clone();
                                    let bounds = platform::get_virtual_screen_bounds();
                                    let online_ids: Vec<String> = sessions
                                        .read()
                                        .values()
                                        .filter(|s| s.authenticated)
                                        .map(|s| s.client_id.clone())
                                        .collect();

                                    if let Some(tr) = check_host_edge_transition(
                                        x,
                                        y,
                                        bounds,
                                        &cfg.host.host_screen,
                                        &cfg.host.clients,
                                        &online_ids,
                                        cfg.host.dead_corner_px,
                                    ) {
                                        if cfg.host.switch_delay_ms > 0 {
                                            let ready = match &edge_dwell_start {
                                                Some((cid, t0)) if cid == &tr.client_id => {
                                                    t0.elapsed() >= Duration::from_millis(cfg.host.switch_delay_ms as u64)
                                                }
                                                _ => {
                                                    edge_dwell_start = Some((tr.client_id.clone(), Instant::now()));
                                                    false
                                                }
                                            };
                                            if !ready {
                                                continue;
                                            }
                                        }
                                        edge_dwell_start = None;

                                        let target = sessions
                                            .read()
                                            .values()
                                            .find(|s| s.authenticated && s.client_id == tr.client_id)
                                            .map(|s| (s.addr, s.width as i32, s.height as i32, s.screen_name.clone()));

                                        if let Some((addr, cw, ch, sname)) = target {
                                            let vx = (tr.norm_x as f64) * (cw.max(1) as f64);
                                            let vy = (tr.norm_y as f64) * (ch.max(1) as f64);
                                            *active_remote.write() = Some(ActiveRemoteState {
                                                client_id: tr.client_id.clone(),
                                                addr,
                                                entry_edge: tr.edge,
                                                vx,
                                                vy,
                                                width: cw.max(1),
                                                height: ch.max(1),
                                                smooth_dx: 0.0,
                                                smooth_dy: 0.0,
                                                last_move_at: Instant::now(),
                                            });
                                            capture.set_remote_active(true);

                                            if platform::is_foreground_window_elevated() {
                                                let should_warn = last_uipi_warn
                                                    .map(|t| t.elapsed() >= Duration::from_secs(8))
                                                    .unwrap_or(true);
                                                if should_warn {
                                                    last_uipi_warn = Some(Instant::now());
                                                    push_log(
                                                        "[Warning] Elevated (Admin) window focused on Host — Windows UIPI blocks mouse/keyboard hooks. Click 'Run as Admin' or focus a non-Admin window."
                                                            .into(),
                                                    );
                                                }
                                            }

                                            send_pkt(
                                                &udp_socket,
                                                &tcp_peers,
                                                &mut reliable,
                                                &seq,
                                                addr,
                                                true,
                                                PacketPayload::ScreenEnter {
                                                    norm_x: tr.norm_x,
                                                    norm_y: tr.norm_y,
                                                },
                                                &mut pkt_counter,
                                            )
                                            .await;

                                            if cfg.host.clipboard_sync {
                                                let tx_cb = clip_snap_tx.clone();
                                                let cur_seq = platform::get_clipboard_sequence();
                                                if cur_seq == 0 || cur_seq != last_clip_seq.load(Ordering::Relaxed) {
                                                    last_clip_seq.store(cur_seq, Ordering::Relaxed);
                                                    tokio::task::spawn_blocking(move || {
                                                        if let Some(snap) = clipboard::read_os_clipboard() {
                                                            let _ = tx_cb.send(snap);
                                                        }
                                                    });
                                                }

                                                // If Host has copied Explorer files (`CF_HDROP`), stream them to this Client now!
                                                if let Some((paths, drop_hash, total_bytes)) = pending_file_drop.take() {
                                                    if !clip_bridge.is_known_hash(&drop_hash) {
                                                        if paths.len() > MAX_CLIPBOARD_DROP_FILES
                                                            || total_bytes > MAX_CLIPBOARD_DROP_TOTAL_BYTES
                                                        {
                                                            clip_bridge.remember_hash(drop_hash);
                                                            push_log(format!(
                                                                "Clipboard File-Drop skipped ({} file(s), {} MB > 250 MB limit — use right-click Send File via TCP)",
                                                                paths.len(),
                                                                total_bytes / (1024 * 1024)
                                                            ));
                                                        } else {
                                                            clip_bridge.remember_hash(drop_hash);
                                                            let batch_id = rand::random::<u64>();
                                                            let mut offer_list = Vec::new();
                                                            for p in paths {
                                                                if let Ok(offer) = bridge.register_host_offer(
                                                                    tr.client_id.clone(),
                                                                    sname.clone(),
                                                                    p,
                                                                ) {
                                                                    offer_list.push((
                                                                        offer.transfer_id,
                                                                        offer.filename,
                                                                        offer.size,
                                                                    ));
                                                                }
                                                            }
                                                            if !offer_list.is_empty() {
                                                                let count = offer_list.len();
                                                                send_pkt(
                                                                    &udp_socket,
                                                                    &tcp_peers,
                                                                    &mut reliable,
                                                                    &seq,
                                                                    addr,
                                                                    true,
                                                                    PacketPayload::ClipboardFilesOffer {
                                                                        batch_id,
                                                                        files: offer_list,
                                                                    },
                                                                    &mut pkt_counter,
                                                                )
                                                                .await;
                                                                push_log(format!(
                                                                    "Clipboard File-Drop -> {sname}: streaming {count} file(s) via TCP"
                                                                ));
                                                            }
                                                        }
                                                    }
                                                }
                                            }

                                            push_log(format!("SWITCH CONTROL -> {}", sname.to_uppercase()));
                                        }
                                    } else {
                                        edge_dwell_start = None;
                                    }
                                }
                                CapturedInput::Key { key, pressed } => {
                                    let _ = platform::inject_key(key, pressed);
                                }
                                _ => {}
                            }
                        } else {
                            let mut return_to_host: Option<(SocketAddr, i32, i32)> = None;
                            let mut forward_item: Option<(SocketAddr, bool, PacketPayload)> = None;
                            let locked = cursor_locked.load(Ordering::SeqCst);

                            let ev = match ev {
                                CapturedInput::RawDelta { mut dx, mut dy } => {
                                    while let Ok(next_ev) = input_rx.try_recv() {
                                        match next_ev {
                                            CapturedInput::RawDelta { dx: ndx, dy: ndy } => {
                                                dx += ndx;
                                                dy += ndy;
                                            }
                                            CapturedInput::EdgeProbe { .. } => {}
                                            other => {
                                                pending_input = Some(other);
                                                break;
                                            }
                                        }
                                    }
                                    CapturedInput::RawDelta { dx, dy }
                                }
                                other => other,
                            };

                            let active_cid = active_remote.read().as_ref().map(|r| r.client_id.clone());
                            let (sens, accel, smooth, scroll_sens) = if let Some(ref cid) = active_cid {
                                config
                                    .read()
                                    .host
                                    .clients
                                    .iter()
                                    .find(|c| &c.id == cid)
                                    .map(|c| {
                                        (
                                            c.mouse_sensitivity,
                                            c.mouse_acceleration,
                                            c.mouse_smoothing,
                                            c.scroll_sensitivity,
                                        )
                                    })
                                    .unwrap_or((1.6, 0.35, 0.0, 1.0))
                            } else {
                                (1.6, 0.35, 0.0, 1.0)
                            };

                            {
                                let mut rem_guard = active_remote.write();
                                if let Some(rem) = rem_guard.as_mut() {
                                    match ev {
                                        CapturedInput::RawDelta { dx, dy } => {
                                            let now = Instant::now();
                                            let dt_ms = now.duration_since(rem.last_move_at).as_secs_f64() * 1000.0;
                                            rem.last_move_at = now;

                                            let (mdx, mdy) = transform_mouse_delta(
                                                dx,
                                                dy,
                                                dt_ms,
                                                sens,
                                                accel,
                                                smooth,
                                                &mut rem.smooth_dx,
                                                &mut rem.smooth_dy,
                                            );

                                            let max_x = (rem.width - 1).max(1) as f64;
                                            let max_y = (rem.height - 1).max(1) as f64;
                                            rem.vx = (rem.vx + mdx).clamp(-2.0, max_x + 2.0);
                                            rem.vy = (rem.vy + mdy).clamp(-2.0, max_y + 2.0);

                                            let leave = !locked
                                                && match rem.entry_edge {
                                                    Edge::Right => rem.vx < 0.0,
                                                    Edge::Left => rem.vx > max_x,
                                                    Edge::Bottom => rem.vy < 0.0,
                                                    Edge::Top => rem.vy > max_y,
                                                };

                                            if leave {
                                                let bounds = platform::get_virtual_screen_bounds();
                                                let norm_x = (rem.vx / max_x).clamp(0.0, 1.0) as f32;
                                                let norm_y = (rem.vy / max_y).clamp(0.0, 1.0) as f32;
                                                let hx = match rem.entry_edge {
                                                    Edge::Right => bounds.x + bounds.width as i32 - 6,
                                                    Edge::Left => bounds.x + 6,
                                                    _ => bounds.x + (norm_x * bounds.width as f32) as i32,
                                                };
                                                let hy = match rem.entry_edge {
                                                    Edge::Bottom => bounds.y + bounds.height as i32 - 6,
                                                    Edge::Top => bounds.y + 6,
                                                    _ => bounds.y + (norm_y * bounds.height as f32) as i32,
                                                };
                                                return_to_host = Some((rem.addr, hx, hy));
                                            } else {
                                                rem.vx = rem.vx.clamp(0.0, max_x);
                                                rem.vy = rem.vy.clamp(0.0, max_y);
                                                let norm_x = (rem.vx / max_x) as f32;
                                                let norm_y = (rem.vy / max_y) as f32;
                                                forward_item = Some((
                                                    rem.addr,
                                                    false,
                                                    PacketPayload::MouseMove {
                                                        dx: mdx.round() as i32,
                                                        dy: mdy.round() as i32,
                                                        norm_x,
                                                        norm_y,
                                                    },
                                                ));
                                            }
                                        }
                                        CapturedInput::EdgeProbe { .. } => {}
                                        CapturedInput::MouseButton { button, pressed } => {
                                            forward_item = Some((
                                                rem.addr,
                                                true,
                                                PacketPayload::MouseButton { button, pressed },
                                            ));
                                        }
                                        CapturedInput::MouseScroll { dx, dy } => {
                                            let sdx = (dx as f64 * scroll_sens).round() as i32;
                                            let sdy = (dy as f64 * scroll_sens).round() as i32;
                                            forward_item = Some((
                                                rem.addr,
                                                false,
                                                PacketPayload::MouseScroll { dx: sdx, dy: sdy },
                                            ));
                                        }
                                        CapturedInput::Key { key, pressed } => {
                                            forward_item = Some((
                                                rem.addr,
                                                true,
                                                PacketPayload::KeyEvent { key, pressed },
                                            ));
                                        }
                                    }
                                }
                                if return_to_host.is_some() {
                                    *rem_guard = None;
                                }
                            }

                            if let Some((addr, hx, hy)) = return_to_host {
                                capture.set_remote_active(false);
                                platform::move_cursor_abs(hx, hy);
                                send_pkt(&udp_socket, &tcp_peers, &mut reliable, &seq, addr, true, PacketPayload::ScreenLeave, &mut pkt_counter).await;
                                push_log("RETURN CONTROL -> HOST".into());
                            } else if let Some((addr, is_rel, payload)) = forward_item {
                                send_pkt(&udp_socket, &tcp_peers, &mut reliable, &seq, addr, is_rel, payload, &mut pkt_counter).await;
                            }
                        }
                    }
                    Some(snap) = clip_snap_rx.recv() => {
                        match snap {
                            ClipboardSnapshot::Bundle { bundle, hash } => {
                                if !clip_bridge.is_known_hash(&hash) {
                                    pending_file_drop = None;
                                    let summary = bundle.summary();
                                    match bundle.encode_wire() {
                                        Ok((wire, digest, compressed)) => {
                                            let stored = clip_bridge.set_host_offer(
                                                wire,
                                                digest,
                                                summary.clone(),
                                            );
                                            let comp_tag = if compressed { " [zip]" } else { "" };
                                            let addrs: Vec<SocketAddr> = sessions
                                                .read()
                                                .values()
                                                .filter(|s| s.authenticated)
                                                .map(|s| s.addr)
                                                .collect();
                                            if !addrs.is_empty() {
                                                push_log(format!("Clipboard Sync -> Client: {summary}{comp_tag}"));
                                                for addr in addrs {
                                                    send_pkt(
                                                        &udp_socket,
                                                        &tcp_peers,
                                                        &mut reliable,
                                                        &seq,
                                                        addr,
                                                        true,
                                                        PacketPayload::ClipboardOffer {
                                                            clip_id: stored.clip_id,
                                                            total_bytes: stored.wire_bytes.len() as u32,
                                                            sha256: stored.sha256,
                                                        },
                                                        &mut pkt_counter,
                                                    )
                                                    .await;
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            push_log(format!("[Warning] Clipboard encode skipped: {e}"));
                                        }
                                    }
                                }
                            }
                            ClipboardSnapshot::FileDrop { paths, hash, total_bytes } => {
                                if !clip_bridge.is_known_hash(&hash) {
                                    // If already on a remote screen, stream immediately; otherwise wait until ScreenEnter.
                                    let active_target = active_remote.read().as_ref().map(|r| {
                                        let sname = sessions
                                            .read()
                                            .get(&r.addr)
                                            .map(|s| s.screen_name.clone())
                                            .unwrap_or_else(|| r.client_id.clone());
                                        (r.addr, r.client_id.clone(), sname)
                                    });
                                    if let Some((addr, cid, sname)) = active_target {
                                        if paths.len() <= MAX_CLIPBOARD_DROP_FILES
                                            && total_bytes <= MAX_CLIPBOARD_DROP_TOTAL_BYTES
                                        {
                                            clip_bridge.remember_hash(hash);
                                            let batch_id = rand::random::<u64>();
                                            let mut offer_list = Vec::new();
                                            for p in paths {
                                                if let Ok(offer) = bridge.register_host_offer(cid.clone(), sname.clone(), p) {
                                                    offer_list.push((offer.transfer_id, offer.filename, offer.size));
                                                }
                                            }
                                            if !offer_list.is_empty() {
                                                send_pkt(
                                                    &udp_socket,
                                                    &tcp_peers,
                                                    &mut reliable,
                                                    &seq,
                                                    addr,
                                                    true,
                                                    PacketPayload::ClipboardFilesOffer {
                                                        batch_id,
                                                        files: offer_list,
                                                    },
                                                    &mut pkt_counter,
                                                )
                                                .await;
                                            }
                                        }
                                    } else {
                                        pending_file_drop = Some((paths, hash, total_bytes));
                                    }
                                }
                            }
                        }
                    }
                    Some((skip_src, clip_id, total_bytes, sha256)) = clip_bcast_rx.recv() => {
                        let addrs: Vec<SocketAddr> = sessions
                            .read()
                            .values()
                            .filter(|s| s.authenticated && Some(s.addr) != skip_src)
                            .map(|s| s.addr)
                            .collect();
                        for addr in addrs {
                            send_pkt(
                                &udp_socket,
                                &tcp_peers,
                                &mut reliable,
                                &seq,
                                addr,
                                true,
                                PacketPayload::ClipboardOffer {
                                    clip_id,
                                    total_bytes,
                                    sha256,
                                },
                                &mut pkt_counter,
                            )
                            .await;
                        }
                    }
                    Some(msg) = tcp_in_rx.recv() => {
                        handle_incoming_packet!(msg.src, msg.pkt, true);
                    }
                    Ok((len, src)) = udp_socket.recv_from(&mut buf) => {
                        if let Ok(pkt) = Packet::decode(&buf[..len]) {
                            handle_incoming_packet!(src, pkt, false);
                        }
                    }
                    _ = clip_interval.tick() => {
                        if config.read().host.clipboard_sync {
                            clip_poll_ticks = clip_poll_ticks.wrapping_add(1);
                            let cur_seq = platform::get_clipboard_sequence();
                            let should_read = (cur_seq != 0 && cur_seq != last_clip_seq.load(Ordering::Relaxed))
                                || (cur_seq == 0 && clip_poll_ticks % 4 == 0);
                            if should_read {
                                last_clip_seq.store(cur_seq, Ordering::Relaxed);
                                let tx_cb = clip_snap_tx.clone();
                                tokio::task::spawn_blocking(move || {
                                    if let Some(snap) = clipboard::read_os_clipboard() {
                                        let _ = tx_cb.send(snap);
                                    }
                                });
                            }
                        }
                    }
                    _ = retransmit_interval.tick() => {
                        for (dest, data) in reliable.collect_retransmits() {
                            let _ = udp_socket.send_to(&data, dest).await;
                        }
                    }
                    _ = pps_interval.tick() => {
                        pps_metric.store(pkt_counter, Ordering::Relaxed);
                        pkt_counter = 0;
                    }
                    _ = ping_interval.tick() => {
                        let now_ms = now_millis();
                        let mut timed_out = Vec::new();
                        let addrs: Vec<SocketAddr> = {
                            let mut map = sessions.write();
                            map.retain(|addr, s| {
                                let alive = s.last_seen.elapsed() < Duration::from_secs(10);
                                if !alive {
                                    timed_out.push((*addr, s.screen_name.clone()));
                                }
                                alive
                            });
                            map.values().filter(|s| s.authenticated).map(|s| s.addr).collect()
                        };

                        for (addr, sname) in timed_out {
                            reliable.clear_peer(addr);
                            push_log(format!("CLIENT '{sname}' TIMED OUT"));
                            let mut rem = active_remote.write();
                            if rem.as_ref().map(|r| r.addr == addr).unwrap_or(false) {
                                *rem = None;
                                capture.set_remote_active(false);
                                push_log("TIMED-OUT ACTIVE CLIENT // RETURNED CONTROL -> HOST".into());
                            }
                        }

                        for addr in addrs {
                            send_pkt(
                                &udp_socket,
                                &tcp_peers,
                                &mut reliable,
                                &seq,
                                addr,
                                false,
                                PacketPayload::Ping { timestamp_ms: now_ms },
                                &mut pkt_counter,
                            )
                            .await;
                        }
                    }
                }
            }

            running.store(false, Ordering::SeqCst);
            tcp_accept_handle.abort();
            capture.set_remote_active(false);
            capture.stop();
            *active_remote.write() = None;
            sessions.write().clear();
            tcp_peers.write().clear();
            pps_metric.store(0, Ordering::Relaxed);
            push_log("HOST SERVER STOPPED".into());
        });

        Ok(())
    }

    pub async fn stop(&self) {
        let tx = self.cmd_tx.write().take();
        if let Some(tx) = tx {
            let _ = tx.send(HostCmd::Stop).await;
        }
        self.running.store(false, Ordering::SeqCst);
    }
}

fn format_bind_error(proto: &str, port: u16, err: &std::io::Error) -> String {
    use std::io::ErrorKind;
    match err.kind() {
        ErrorKind::AddrInUse => format!(
            "Cannot bind {proto} port {port}: port is already in use by another process or TikusHub instance."
        ),
        ErrorKind::PermissionDenied => format!(
            "Cannot bind {proto} port {port}: permission denied (reserved/excluded Windows port or requires Administrator)."
        ),
        _ => format!("Cannot bind {proto} port {port}: {err}"),
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_transform_scales_and_accelerates() {
        let (mut sx, mut sy) = (0.0, 0.0);
        let (dx, dy) = transform_mouse_delta(10, -5, 8.0, 2.0, 0.0, 0.0, &mut sx, &mut sy);
        assert!((dx - 20.0).abs() < 1e-6);
        assert!((dy + 10.0).abs() < 1e-6);

        let (slow_x, _) = transform_mouse_delta(2, 0, 16.0, 1.5, 0.5, 0.0, &mut sx, &mut sy);
        let (fast_x, _) = transform_mouse_delta(20, 0, 4.0, 1.5, 0.5, 0.0, &mut sx, &mut sy);
        assert!(fast_x / 20.0 > slow_x / 2.0);
    }
}

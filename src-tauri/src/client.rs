use crate::config::{ClientConfig, TransportMode};
use crate::file_bridge::{self, FileBridgeState, IncomingFileOffer, TCP_MAGIC_KVM};
use crate::keycodes::CanonicalKey;
use crate::platform::{self, KeepAwakeGuard};
use crate::protocol::{compute_auth_digest, Packet, PacketPayload};
use crate::reliable::ReliableTracker;
use parking_lot::RwLock;
use serde::Serialize;
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;

const MAX_TCP_KVM_FRAME: usize = 128 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct ClientStatus {
    pub connected: bool,
    pub connecting: bool,
    pub server_addr: String,
    pub active_here: bool,
    pub status_message: String,
    pub screen_width: u32,
    pub screen_height: u32,
    pub packets_per_sec: u32,
    pub keep_awake_active: bool,
    pub active_transport: String, // "UDP" | "TCP" | "--"
    pub logs: Vec<String>,
}

enum ClientCmd {
    Stop,
    SyncResolution { width: u32, height: u32 },
}

pub struct ClientEngine {
    connected: Arc<AtomicBool>,
    connecting: Arc<AtomicBool>,
    active_here: Arc<AtomicBool>,
    keep_awake_active: Arc<AtomicBool>,
    screen_width: Arc<AtomicU32>,
    screen_height: Arc<AtomicU32>,
    packets_per_sec: Arc<AtomicU32>,
    active_transport: Arc<RwLock<String>>,
    status_message: Arc<RwLock<String>>,
    server_addr: Arc<RwLock<String>>,
    logs: Arc<RwLock<Vec<String>>>,
    seq: Arc<AtomicU32>,
    cmd_tx: Arc<RwLock<Option<mpsc::Sender<ClientCmd>>>>,
}

impl ClientEngine {
    pub fn new() -> Self {
        let b = platform::get_virtual_screen_bounds();
        Self {
            connected: Arc::new(AtomicBool::new(false)),
            connecting: Arc::new(AtomicBool::new(false)),
            active_here: Arc::new(AtomicBool::new(false)),
            keep_awake_active: Arc::new(AtomicBool::new(false)),
            screen_width: Arc::new(AtomicU32::new(b.width)),
            screen_height: Arc::new(AtomicU32::new(b.height)),
            packets_per_sec: Arc::new(AtomicU32::new(0)),
            active_transport: Arc::new(RwLock::new("--".into())),
            status_message: Arc::new(RwLock::new("DISCONNECTED".into())),
            server_addr: Arc::new(RwLock::new(String::new())),
            logs: Arc::new(RwLock::new(Vec::new())),
            seq: Arc::new(AtomicU32::new(1)),
            cmd_tx: Arc::new(RwLock::new(None)),
        }
    }

    pub fn log(&self, msg: impl Into<String>) {
        let mut l = self.logs.write();
        l.push(msg.into());
        if l.len() > 140 {
            let drain = l.len() - 140;
            l.drain(0..drain);
        }
    }

    pub fn status(&self) -> ClientStatus {
        ClientStatus {
            connected: self.connected.load(Ordering::SeqCst),
            connecting: self.connecting.load(Ordering::SeqCst),
            server_addr: self.server_addr.read().clone(),
            active_here: self.active_here.load(Ordering::SeqCst),
            status_message: self.status_message.read().clone(),
            screen_width: self.screen_width.load(Ordering::Relaxed),
            screen_height: self.screen_height.load(Ordering::Relaxed),
            packets_per_sec: self.packets_per_sec.load(Ordering::Relaxed),
            keep_awake_active: self.keep_awake_active.load(Ordering::Relaxed),
            active_transport: self.active_transport.read().clone(),
            logs: self.logs.read().clone(),
        }
    }

    pub async fn sync_current_resolution(&self) -> (u32, u32, bool) {
        let b = platform::get_virtual_screen_bounds();
        self.screen_width.store(b.width, Ordering::Relaxed);
        self.screen_height.store(b.height, Ordering::Relaxed);

        let tx = self.cmd_tx.read().clone();
        let sent = if let Some(tx) = tx {
            tx.send(ClientCmd::SyncResolution {
                width: b.width,
                height: b.height,
            })
            .await
            .is_ok()
        } else {
            false
        };

        self.log(if sent {
            format!("RESOLUTION SYNC // SENT {}x{} TO HOST", b.width, b.height)
        } else {
            format!(
                "RESOLUTION UPDATED LOCALLY // {}x{} (WILL SEND ON CONNECT)",
                b.width, b.height
            )
        });
        (b.width, b.height, sent)
    }

    pub async fn connect(
        &self,
        cfg: ClientConfig,
        bridge: Arc<FileBridgeState>,
    ) -> anyhow::Result<()> {
        if self.connected.load(Ordering::SeqCst) || self.connecting.load(Ordering::SeqCst) {
            return Ok(());
        }

        let server_ip = cfg.server_ip.trim().to_string();
        if server_ip.is_empty() {
            let msg = "Host IP or hostname is empty. Enter a valid Host address first.";
            self.log(format!("[Error] {msg}"));
            anyhow::bail!("{msg}");
        }
        if cfg.port == 0 {
            let msg = "Invalid port 0. Please specify a valid port (1–65535).";
            self.log(format!("[Error] {msg}"));
            anyhow::bail!("{msg}");
        }

        let target = format!("{server_ip}:{}", cfg.port);
        self.connecting.store(true, Ordering::SeqCst);
        *self.server_addr.write() = target.clone();
        *self.status_message.write() = format!("Connecting to {target}...");

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<ClientCmd>(8);
        *self.cmd_tx.write() = Some(cmd_tx);

        let (clip_out_tx, mut clip_out_rx) = mpsc::unbounded_channel::<String>();

        let connected = Arc::clone(&self.connected);
        let connecting = Arc::clone(&self.connecting);
        let active_here = Arc::clone(&self.active_here);
        let keep_awake_active = Arc::clone(&self.keep_awake_active);
        let screen_width = Arc::clone(&self.screen_width);
        let screen_height = Arc::clone(&self.screen_height);
        let pps_metric = Arc::clone(&self.packets_per_sec);
        let active_transport = Arc::clone(&self.active_transport);
        let status_message = Arc::clone(&self.status_message);
        let logs = Arc::clone(&self.logs);
        let seq = Arc::clone(&self.seq);

        let push_log = move |msg: String| {
            let mut l = logs.write();
            l.push(msg);
            if l.len() > 140 {
                let drain = l.len() - 140;
                l.drain(0..drain);
            }
        };

        let bounds = platform::get_virtual_screen_bounds();
        screen_width.store(bounds.width, Ordering::Relaxed);
        screen_height.store(bounds.height, Ordering::Relaxed);

        let local_hostname = hostname::get()
            .ok()
            .and_then(|s| s.into_string().ok())
            .unwrap_or_else(|| cfg.screen_name.clone());

        let sw_clone = Arc::clone(&screen_width);
        let sh_clone = Arc::clone(&screen_height);
        let sname_clone = cfg.screen_name.clone();
        let make_hello = move |s: u32| {
            Packet::new(
                s,
                true,
                PacketPayload::Hello {
                    screen_name: sname_clone.clone(),
                    hostname: local_hostname.clone(),
                    width: sw_clone.load(Ordering::Relaxed),
                    height: sh_clone.load(Ordering::Relaxed),
                },
            )
        };

        // Decide initial transport: TCP if explicitly requested, else UDP (Auto falls back to TCP after 2.5s!)
        let start_tcp = cfg.transport == TransportMode::Tcp;

        tokio::spawn(async move {
            let mut use_tcp = start_tcp;
            let mut udp_attempts: u32 = 0;

            let mut udp_socket: Option<Arc<UdpSocket>>;
            let mut tcp_out_tx: Option<mpsc::UnboundedSender<Vec<u8>>>;
            let (tcp_in_tx, mut tcp_in_rx) = mpsc::unbounded_channel::<Option<Packet>>();
            let mut tcp_reader_handle: Option<tokio::task::JoinHandle<()>> = None;
            let mut tcp_writer_handle: Option<tokio::task::JoinHandle<()>> = None;
            let mut peer_addr: SocketAddr = "127.0.0.1:24800".parse().unwrap();

            // Helper closure-style macro to open transport
            macro_rules! open_transport {
                ($as_tcp:expr) => {{
                    if let Some(h) = tcp_reader_handle.take() { h.abort(); }
                    if let Some(h) = tcp_writer_handle.take() { h.abort(); }
                    tcp_out_tx = None;
                    udp_socket = None;

                    if $as_tcp {
                        *active_transport.write() = "TCP".into();
                        match TcpStream::connect(&target).await {
                            Ok(mut stream) => {
                                let _ = stream.set_nodelay(true);
                                if let Ok(pa) = stream.peer_addr() {
                                    peer_addr = pa;
                                }
                                if stream.write_all(TCP_MAGIC_KVM).await.is_ok() {
                                    let (mut reader, mut writer) = stream.into_split();
                                    let (otx, mut orx) = mpsc::unbounded_channel::<Vec<u8>>();
                                    tcp_out_tx = Some(otx);

                                    tcp_writer_handle = Some(tokio::spawn(async move {
                                        while let Some(data) = orx.recv().await {
                                            let len = (data.len() as u32).to_le_bytes();
                                            if writer.write_all(&len).await.is_err()
                                                || writer.write_all(&data).await.is_err()
                                            {
                                                break;
                                            }
                                        }
                                    }));

                                    let itx = tcp_in_tx.clone();
                                    tcp_reader_handle = Some(tokio::spawn(async move {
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
                                                let _ = itx.send(Some(pkt));
                                            }
                                        }
                                        let _ = itx.send(None); // EOF signal
                                    }));

                                    let h = make_hello(seq.fetch_add(1, Ordering::Relaxed));
                                    if let Some(ref tx) = tcp_out_tx {
                                        let _ = tx.send(h.encode());
                                    }
                                    push_log(format!("TCP HANDSHAKE // SENT HELLO TO {target}"));
                                }
                            }
                            Err(e) => {
                                push_log(format!("[Error] TCP connection to {target} failed: {e}"));
                                *status_message.write() = format!("TCP error: {e}");
                            }
                        }
                    } else {
                        *active_transport.write() = "UDP".into();
                        match UdpSocket::bind("0.0.0.0:0").await {
                            Ok(sock) => match sock.connect(&target).await {
                                Ok(()) => {
                                    if let Ok(pa) = sock.peer_addr() {
                                        peer_addr = pa;
                                    }
                                    let h = make_hello(seq.fetch_add(1, Ordering::Relaxed));
                                    if let Err(e) = sock.send(&h.encode()).await {
                                        push_log(format!("[Error] UDP send failed ({target}): {e}"));
                                    } else {
                                        push_log(format!("UDP handshake sent to {target}"));
                                    }
                                    udp_socket = Some(Arc::new(sock));
                                }
                                Err(e) => {
                                    push_log(format!("[Error] Cannot resolve/connect UDP target '{target}': {e}"));
                                    *status_message.write() = format!("Error: {e}");
                                }
                            },
                            Err(e) => {
                                push_log(format!("[Error] Failed to open local UDP socket: {e}"));
                                *status_message.write() = format!("Error: {e}");
                            }
                        }
                    }
                }};
            }

            open_transport!(use_tcp);

            let mut buf = vec![0u8; 64 * 1024];
            let mut retry_hello = tokio::time::interval(Duration::from_millis(2500));
            let mut retransmit_interval = tokio::time::interval(Duration::from_millis(35));
            let mut clip_interval = tokio::time::interval(Duration::from_millis(250));
            let mut pps_interval = tokio::time::interval(Duration::from_secs(1));
            let mut pkt_counter: u32 = 0;

            let mut reliable = ReliableTracker::new();
            let mut last_host_msg = Instant::now();
            let mut last_uipi_warn: Option<Instant> = None;
            let mut held_keys: HashSet<CanonicalKey> = HashSet::new();
            let mut held_buttons: HashSet<u8> = HashSet::new();
            let mut keep_awake_guard: Option<KeepAwakeGuard> = None;

            let last_clip_seq = Arc::new(AtomicU32::new(platform::get_clipboard_sequence()));
            let last_clip_text = Arc::new(RwLock::new(String::new()));

            let release_all_held = |keys: &mut HashSet<CanonicalKey>, buttons: &mut HashSet<u8>| {
                for k in keys.drain() {
                    let _ = platform::inject_key(k, false);
                }
                for b in buttons.drain() {
                    platform::inject_mouse_button(b, false);
                }
            };

            macro_rules! send_out {
                ($is_rel:expr, $payload:expr) => {{
                    let s = seq.fetch_add(1, Ordering::Relaxed);
                    let pkt = Packet::new(s, $is_rel, $payload);
                    let bytes = pkt.encode();
                    pkt_counter = pkt_counter.saturating_add(1);
                    if let Some(ref tx) = tcp_out_tx {
                        let _ = tx.send(bytes);
                    } else if let Some(ref sock) = udp_socket {
                        let _ = sock.send(&bytes).await;
                        if $is_rel {
                            reliable.track_sent(peer_addr, s, bytes);
                        }
                    }
                }};
            }

            macro_rules! handle_packet {
                ($pkt:expr, $is_tcp:expr) => {{
                    let pkt = $pkt;
                    let is_tcp = $is_tcp;
                    pkt_counter = pkt_counter.saturating_add(1);
                    last_host_msg = Instant::now();

                    let mut skip = false;
                    if !is_tcp && pkt.reliable {
                        if let Some(ref sock) = udp_socket {
                            let ack = Packet::new(0, false, PacketPayload::Ack { acked_seq: pkt.seq });
                            let _ = sock.send(&ack.encode()).await;
                        }
                        if reliable.is_duplicate_reliable(peer_addr, pkt.seq) {
                            skip = true;
                        }
                    }

                    let mut should_break = false;
                    if !skip {
                        match pkt.payload {
                            PacketPayload::Ack { acked_seq } => {
                                reliable.on_ack(peer_addr, acked_seq);
                            }
                            PacketPayload::AuthChallenge { nonce, .. } => {
                                let pw = cfg.password.clone().unwrap_or_default();
                                let digest = compute_auth_digest(&nonce, &pw);
                                send_out!(true, PacketPayload::AuthResponse { digest });
                            }
                            PacketPayload::HelloAck { accepted, reason, .. } => {
                                connecting.store(false, Ordering::SeqCst);
                                if accepted {
                                    connected.store(true, Ordering::SeqCst);
                                    if cfg.keep_awake && keep_awake_guard.is_none() {
                                        keep_awake_guard = Some(KeepAwakeGuard::start());
                                        keep_awake_active.store(true, Ordering::Relaxed);
                                        push_log("KEEP-AWAKE // PREVENTING DISPLAY SLEEP & SCREEN LOCK".into());
                                    }
                                    let proto_tag = if is_tcp { "TCP" } else { "UDP" };
                                    *status_message.write() = format!("CONNECTED ({proto_tag}) // {target}");
                                    push_log(format!("CONNECTED // {reason}"));
                                } else {
                                    connected.store(false, Ordering::SeqCst);
                                    *status_message.write() = format!("REJECTED // {reason}");
                                    push_log(format!("REJECTED BY HOST // {reason}"));
                                    should_break = true;
                                }
                            }
                            PacketPayload::Ping { timestamp_ms } => {
                                if cfg.keep_awake {
                                    platform::pulse_keep_awake();
                                }
                                send_out!(false, PacketPayload::Pong { timestamp_ms });
                            }
                            PacketPayload::ScreenEnter { norm_x, norm_y } => {
                                platform::release_focus_sink();
                                active_here.store(true, Ordering::SeqCst);
                                platform::wake_display_and_cursor(norm_x, norm_y);
                                push_log("CONTROL ENTERED THIS SCREEN".into());
                            }
                            PacketPayload::ScreenLeave => {
                                active_here.store(false, Ordering::SeqCst);
                                release_all_held(&mut held_keys, &mut held_buttons);
                                platform::defocus_own_window_if_foreground();
                                platform::inject_hide_cursor_corner();

                                if cfg.clipboard_sync {
                                    let cur_seq = platform::get_clipboard_sequence();
                                    if cur_seq == 0 || cur_seq != last_clip_seq.load(Ordering::Relaxed) {
                                        last_clip_seq.store(cur_seq, Ordering::Relaxed);
                                        let tx_cb = clip_out_tx.clone();
                                        tokio::task::spawn_blocking(move || {
                                            if let Some(txt) = platform::get_clipboard_text_reliable() {
                                                let _ = tx_cb.send(txt);
                                            }
                                        });
                                    }
                                }
                                push_log("CONTROL LEFT SCREEN // CURSOR HIDDEN".into());
                            }
                            PacketPayload::MouseMove { dx, dy, norm_x, norm_y } => {
                                if active_here.load(Ordering::SeqCst)
                                    && (is_tcp || reliable.is_fresh_unreliable(peer_addr, pkt.seq))
                                {
                                    platform::inject_mouse_move_norm(norm_x, norm_y, dx, dy);
                                }
                            }
                            PacketPayload::MouseButton { button, pressed } => {
                                let is_active = active_here.load(Ordering::SeqCst);
                                if pressed {
                                    if is_active {
                                        held_buttons.insert(button);
                                        platform::inject_mouse_button(button, true);
                                    }
                                } else if is_active || held_buttons.contains(&button) {
                                    held_buttons.remove(&button);
                                    platform::inject_mouse_button(button, false);
                                }
                            }
                            PacketPayload::MouseScroll { dx, dy } => {
                                if active_here.load(Ordering::SeqCst) {
                                    platform::inject_mouse_scroll(dx, dy);
                                }
                            }
                            PacketPayload::KeyEvent { key, pressed } => {
                                let is_active = active_here.load(Ordering::SeqCst);
                                let should_inject = if pressed {
                                    if is_active {
                                        held_keys.insert(key);
                                        true
                                    } else {
                                        false
                                    }
                                } else if is_active || held_keys.contains(&key) {
                                    held_keys.remove(&key);
                                    true
                                } else {
                                    false
                                };
                                if should_inject && !platform::inject_key(key, pressed) {
                                    let should_warn = last_uipi_warn
                                        .map(|t| t.elapsed() >= Duration::from_secs(10))
                                        .unwrap_or(true);
                                    if should_warn {
                                        last_uipi_warn = Some(Instant::now());
                                        push_log(
                                            "[Warning] Keyboard injection blocked by Windows UIPI — focused window may require Administrator (run TikusHub as Administrator)."
                                                .into(),
                                        );
                                    }
                                }
                            }
                            PacketPayload::ClipboardText { text } => {
                                if cfg.clipboard_sync {
                                    let should_apply = {
                                        let mut guard = last_clip_text.write();
                                        if *guard != text {
                                            *guard = text.clone();
                                            true
                                        } else {
                                            false
                                        }
                                    };
                                    if should_apply {
                                        let seq_ref = Arc::clone(&last_clip_seq);
                                        tokio::task::spawn_blocking(move || {
                                            if platform::set_clipboard_text_reliable(&text) {
                                                seq_ref.store(
                                                    platform::get_clipboard_sequence(),
                                                    Ordering::Relaxed,
                                                );
                                            }
                                        });
                                    }
                                }
                            }
                            PacketPayload::FileOffer { transfer_id, filename, size } => {
                                if cfg.auto_accept_files {
                                    push_log(format!(
                                        "FILE BRIDGE // AUTO-RECEIVING '{filename}' ({} KB) FROM HOST",
                                        size / 1024
                                    ));
                                    let ip = cfg.server_ip.clone();
                                    let port = cfg.port;
                                    let pw = cfg.password.clone();
                                    let b = Arc::clone(&bridge);
                                    tokio::spawn(async move {
                                        let _ = file_bridge::client_pull_file(
                                            ip, port, pw, transfer_id, filename, size, b,
                                        )
                                        .await;
                                    });
                                } else {
                                    bridge.add_incoming_offer(IncomingFileOffer {
                                        transfer_id,
                                        filename: filename.clone(),
                                        size,
                                    });
                                    push_log(format!(
                                        "FILE BRIDGE // INCOMING OFFER '{filename}' ({} KB) — AWAITING ACCEPT",
                                        size / 1024
                                    ));
                                }
                            }
                            PacketPayload::Disconnect => {
                                release_all_held(&mut held_keys, &mut held_buttons);
                                keep_awake_guard = None;
                                keep_awake_active.store(false, Ordering::Relaxed);
                                if cfg.auto_reconnect {
                                    connected.store(false, Ordering::SeqCst);
                                    connecting.store(true, Ordering::SeqCst);
                                    active_here.store(false, Ordering::SeqCst);
                                    *status_message.write() = format!("RECONNECTING // {target}...");
                                    push_log("HOST CLOSED CONNECTION // WAITING TO RECONNECT".into());
                                } else {
                                    push_log("HOST CLOSED CONNECTION".into());
                                    should_break = true;
                                }
                            }
                            _ => {}
                        }
                    }
                    should_break
                }};
            }

            loop {
                let udp_recv = async {
                    if let Some(ref sock) = udp_socket {
                        sock.recv(&mut buf).await
                    } else {
                        std::future::pending().await
                    }
                };

                tokio::select! {
                    biased;

                    Some(cmd) = cmd_rx.recv() => {
                        match cmd {
                            ClientCmd::Stop => {
                                let disc = Packet::new(seq.fetch_add(1, Ordering::Relaxed), false, PacketPayload::Disconnect).encode();
                                if let Some(ref tx) = tcp_out_tx {
                                    let _ = tx.send(disc);
                                } else if let Some(ref sock) = udp_socket {
                                    let _ = sock.send(&disc).await;
                                }
                                break;
                            }
                            ClientCmd::SyncResolution { width, height } => {
                                if connected.load(Ordering::SeqCst) {
                                    send_out!(true, PacketPayload::ScreenResolution { width, height });
                                }
                            }
                        }
                    }
                    Some(maybe_pkt) = tcp_in_rx.recv() => {
                        match maybe_pkt {
                            Some(pkt) => {
                                if handle_packet!(pkt, true) {
                                    break;
                                }
                            }
                            None => {
                                // TCP stream closed
                                release_all_held(&mut held_keys, &mut held_buttons);
                                keep_awake_guard = None;
                                keep_awake_active.store(false, Ordering::Relaxed);
                                connected.store(false, Ordering::SeqCst);
                                active_here.store(false, Ordering::SeqCst);
                                tcp_out_tx = None;
                                if cfg.auto_reconnect {
                                    connecting.store(true, Ordering::SeqCst);
                                    *status_message.write() = format!("TCP RECONNECTING // {target}...");
                                    push_log("TCP STREAM CLOSED // WILL RECONNECT".into());
                                } else {
                                    break;
                                }
                            }
                        }
                    }
                    Ok(len) = udp_recv => {
                        if let Ok(pkt) = Packet::decode(&buf[..len]) {
                            if handle_packet!(pkt, false) {
                                break;
                            }
                        }
                    }
                    Some(new_clip) = clip_out_rx.recv() => {
                        if connected.load(Ordering::SeqCst) {
                            let changed = {
                                let mut guard = last_clip_text.write();
                                if *guard != new_clip && !new_clip.is_empty() {
                                    *guard = new_clip.clone();
                                    true
                                } else {
                                    false
                                }
                            };
                            if changed {
                                send_out!(true, PacketPayload::ClipboardText { text: new_clip });
                            }
                        }
                    }
                    _ = clip_interval.tick() => {
                        if cfg.clipboard_sync && connected.load(Ordering::SeqCst) {
                            let cur_seq = platform::get_clipboard_sequence();
                            if cur_seq != 0 && cur_seq != last_clip_seq.load(Ordering::Relaxed) {
                                last_clip_seq.store(cur_seq, Ordering::Relaxed);
                                let tx_cb = clip_out_tx.clone();
                                tokio::task::spawn_blocking(move || {
                                    if let Some(txt) = platform::get_clipboard_text_reliable() {
                                        let _ = tx_cb.send(txt);
                                    }
                                });
                            }
                        }
                    }
                    _ = retransmit_interval.tick() => {
                        if let Some(ref sock) = udp_socket {
                            for (_dest, data) in reliable.collect_retransmits() {
                                let _ = sock.send(&data).await;
                            }
                        }
                    }
                    _ = pps_interval.tick() => {
                        pps_metric.store(pkt_counter, Ordering::Relaxed);
                        pkt_counter = 0;
                    }
                    _ = retry_hello.tick() => {
                        if connected.load(Ordering::SeqCst) {
                            if last_host_msg.elapsed() > Duration::from_secs(10) {
                                connected.store(false, Ordering::SeqCst);
                                active_here.store(false, Ordering::SeqCst);
                                keep_awake_guard = None;
                                keep_awake_active.store(false, Ordering::Relaxed);
                                release_all_held(&mut held_keys, &mut held_buttons);
                                if cfg.auto_reconnect {
                                    connecting.store(true, Ordering::SeqCst);
                                    *status_message.write() = format!("RECONNECTING // {target}...");
                                    push_log("HOST HEARTBEAT TIMED OUT // RECONNECTING...".into());
                                    open_transport!(use_tcp);
                                } else {
                                    push_log("HOST HEARTBEAT TIMED OUT".into());
                                    break;
                                }
                            }
                        } else {
                            if !use_tcp && cfg.transport == TransportMode::Auto {
                                udp_attempts += 1;
                                if udp_attempts >= 2 {
                                    use_tcp = true;
                                    push_log("AUTO TRANSPORT // UDP NO RESPONSE -> FALLING BACK TO TCP".into());
                                    open_transport!(true);
                                    continue;
                                }
                            }
                            if use_tcp && tcp_out_tx.is_none() {
                                open_transport!(true);
                            } else {
                                let h = make_hello(seq.fetch_add(1, Ordering::Relaxed));
                                if let Some(ref tx) = tcp_out_tx {
                                    let _ = tx.send(h.encode());
                                } else if let Some(ref sock) = udp_socket {
                                    let _ = sock.send(&h.encode()).await;
                                }
                            }
                        }
                    }
                }
            }

            if let Some(h) = tcp_reader_handle.take() { h.abort(); }
            if let Some(h) = tcp_writer_handle.take() { h.abort(); }
            drop(keep_awake_guard);
            keep_awake_active.store(false, Ordering::Relaxed);
            platform::release_focus_sink();
            release_all_held(&mut held_keys, &mut held_buttons);
            connected.store(false, Ordering::SeqCst);
            connecting.store(false, Ordering::SeqCst);
            active_here.store(false, Ordering::SeqCst);
            *active_transport.write() = "--".into();
            pps_metric.store(0, Ordering::Relaxed);
            *status_message.write() = "DISCONNECTED".into();
        });

        Ok(())
    }

    pub async fn disconnect(&self) {
        let tx = self.cmd_tx.write().take();
        if let Some(tx) = tx {
            let _ = tx.send(ClientCmd::Stop).await;
        }
        self.connected.store(false, Ordering::SeqCst);
        self.connecting.store(false, Ordering::SeqCst);
        self.active_here.store(false, Ordering::SeqCst);
        self.keep_awake_active.store(false, Ordering::Relaxed);
        *self.active_transport.write() = "--".into();
        *self.status_message.write() = "DISCONNECTED".into();
    }
}

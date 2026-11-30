#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod client;
mod clipboard;
mod config;
mod file_bridge;
mod geometry;
mod host;
mod keycodes;
mod platform;
mod protocol;
mod reliable;
mod webview2_loader;
mod win_service;

use client::{ClientEngine, ClientStatus};
use clipboard::ClipboardBridgeState;
use config::{
    brand_icon_data_url, load_brand_config, load_brand_icon_bytes, load_config,
    portable_config_path, save_config, AppConfig, AppMode, BrandConfig, ClientConfig,
};
use file_bridge::{FileBridgeState, IncomingFileOffer, TransferRecord};
use host::{HostEngine, HostStatus};
use parking_lot::RwLock;
use std::sync::Arc;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, State, WindowEvent};

struct AppState {
    config: Arc<RwLock<AppConfig>>,
    brand: BrandConfig,
    brand_icon_url: String,
    host: Arc<HostEngine>,
    client: Arc<ClientEngine>,
    file_bridge: Arc<FileBridgeState>,
    clip_bridge: Arc<ClipboardBridgeState>,
}

#[tauri::command]
fn get_brand_config(state: State<'_, AppState>) -> BrandConfig {
    state.brand.clone()
}

#[tauri::command]
fn get_brand_icon_data_url(state: State<'_, AppState>) -> String {
    state.brand_icon_url.clone()
}

#[tauri::command]
fn get_config(state: State<'_, AppState>) -> AppConfig {
    state.config.read().clone()
}

#[tauri::command]
fn get_config_path() -> String {
    portable_config_path().display().to_string()
}

#[tauri::command]
fn get_local_ips() -> Vec<String> {
    platform::get_local_ips()
}

#[tauri::command]
fn is_admin() -> bool {
    platform::is_running_as_admin()
}

#[tauri::command]
async fn restart_as_admin(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    if platform::is_running_as_admin() {
        return Ok(());
    }
    state.host.stop().await;
    state.client.disconnect().await;
    match platform::relaunch_as_admin() {
        Ok(()) => {
            win_service::notify_gui_stopped();
            app.exit(0);
            Ok(())
        }
        Err(err) => {
            state.host.log(format!("[Error] Elevation: {err}"));
            state.client.log(format!("[Error] Elevation: {err}"));
            Err(err)
        }
    }
}

#[tauri::command]
fn log_activity(state: State<'_, AppState>, scope: String, message: String) {
    if scope.eq_ignore_ascii_case("client") {
        state.client.log(message);
    } else {
        state.host.log(message);
    }
}

#[tauri::command]
fn register_firewall_rule(state: State<'_, AppState>, port: u16) -> Result<String, String> {
    let res = platform::register_firewall_rule(port);
    match &res {
        Ok(msg) => state.host.log(format!("Firewall: {msg}")),
        Err(err) => state.host.log(format!("[Error] Firewall: {err}")),
    }
    res
}

#[tauri::command]
fn get_service_status() -> win_service::ServiceStatusInfo {
    win_service::query_service_status()
}

#[tauri::command]
fn install_lockscreen_service(state: State<'_, AppState>) -> Result<String, String> {
    let res = win_service::install_service();
    match &res {
        Ok(msg) => {
            state.host.log(format!("Service: {msg}"));
            state.client.log(format!("Service: {msg}"));
        }
        Err(err) => {
            state.host.log(format!("[Error] Service: {err}"));
            state.client.log(format!("[Error] Service: {err}"));
        }
    }
    res
}

#[tauri::command]
fn uninstall_lockscreen_service(state: State<'_, AppState>) -> Result<String, String> {
    let res = win_service::uninstall_service();
    match &res {
        Ok(msg) => {
            state.host.log(format!("Service: {msg}"));
            state.client.log(format!("Service: {msg}"));
        }
        Err(err) => {
            state.host.log(format!("[Error] Service: {err}"));
            state.client.log(format!("[Error] Service: {err}"));
        }
    }
    res
}

#[tauri::command]
fn get_startup_enabled() -> bool {
    platform::get_os_startup_enabled()
}

#[tauri::command]
fn set_auto_start_in_tray(state: State<'_, AppState>, enabled: bool) -> Result<bool, String> {
    platform::set_os_startup_enabled(enabled)?;
    {
        let mut cfg = state.config.write();
        cfg.auto_start_in_tray = enabled;
        save_config(&cfg).map_err(|e| e.to_string())?;
    }
    state.host.log(if enabled {
        "Startup: Auto-start in tray enabled".to_string()
    } else {
        "Startup: Auto-start disabled".to_string()
    });
    Ok(enabled)
}

#[tauri::command]
fn get_local_screen_info() -> (u32, u32, String) {
    let b = platform::get_virtual_screen_bounds();
    let host = hostname::get()
        .ok()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_else(|| "unknown".into());
    (b.width, b.height, host)
}

#[tauri::command]
fn refresh_host_resolution(state: State<'_, AppState>) -> (u32, u32) {
    let b = platform::get_virtual_screen_bounds();
    platform::refresh_capture_bounds();
    let mut cfg = state.config.write();
    cfg.host.host_screen.width = b.width;
    cfg.host.host_screen.height = b.height;
    let _ = save_config(&cfg);
    (b.width, b.height)
}

#[tauri::command]
fn save_app_config(state: State<'_, AppState>, new_config: AppConfig) -> Result<(), String> {
    if let Err(e) = save_config(&new_config) {
        let msg = format!("Failed to save config file: {e}");
        state.host.log(format!("[Error] {msg}"));
        state.client.log(format!("[Error] {msg}"));
        return Err(msg);
    }
    *state.config.write() = new_config;
    Ok(())
}

#[tauri::command]
async fn start_host(state: State<'_, AppState>) -> Result<(), String> {
    state.client.disconnect().await;
    state
        .host
        .start(
            Arc::clone(&state.config),
            Arc::clone(&state.file_bridge),
            Arc::clone(&state.clip_bridge),
        )
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn stop_host(state: State<'_, AppState>) -> Result<(), String> {
    state.host.stop().await;
    Ok(())
}

#[tauri::command]
fn toggle_cursor_lock(state: State<'_, AppState>) -> bool {
    state.host.toggle_cursor_lock()
}

#[tauri::command]
fn get_host_status(state: State<'_, AppState>) -> HostStatus {
    let port = state.config.read().host.port;
    state.host.status(port)
}

#[tauri::command]
async fn connect_client(state: State<'_, AppState>, cfg: ClientConfig) -> Result<(), String> {
    state.host.stop().await;
    {
        let mut guard = state.config.write();
        guard.client = cfg.clone();
        let _ = save_config(&guard);
    }
    state
        .client
        .connect(
            cfg,
            Arc::clone(&state.file_bridge),
            Arc::clone(&state.clip_bridge),
        )
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn disconnect_client(state: State<'_, AppState>) -> Result<(), String> {
    state.client.disconnect().await;
    Ok(())
}

#[tauri::command]
fn get_client_status(state: State<'_, AppState>) -> ClientStatus {
    state.client.status()
}

#[tauri::command]
async fn sync_client_resolution(state: State<'_, AppState>) -> Result<(u32, u32, bool), String> {
    Ok(state.client.sync_current_resolution().await)
}

// ==================== TCP FILE TRANSFER BRIDGE COMMANDS ====================

#[tauri::command]
async fn host_pick_and_send_file(
    state: State<'_, AppState>,
    client_id: String,
) -> Result<String, String> {
    let picked = tokio::task::spawn_blocking(|| {
        platform::pick_file_dialog("tikusHub — Select File to Send to Client")
    })
    .await
    .map_err(|e| e.to_string())?;

    let Some(path) = picked else {
        return Ok("CANCELLED".into());
    };

    match state
        .host
        .offer_file_to_client(client_id, path, Arc::clone(&state.file_bridge))
        .await
    {
        Ok(msg) => Ok(msg),
        Err(e) => {
            let err = e.to_string();
            state.host.log(format!("[Error] File send failed: {err}"));
            Err(err)
        }
    }
}

#[tauri::command]
async fn client_pick_and_send_file(state: State<'_, AppState>) -> Result<String, String> {
    let picked = tokio::task::spawn_blocking(|| {
        platform::pick_file_dialog("tikusHub — Select File to Send to Host")
    })
    .await
    .map_err(|e| e.to_string())?;

    let Some(path) = picked else {
        return Ok("CANCELLED".into());
    };

    let cfg = state.config.read().client.clone();
    let bridge = Arc::clone(&state.file_bridge);
    let client_ref = Arc::clone(&state.client);
    let fname = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    client_ref.log(format!("File Bridge: Sending '{fname}' to Host..."));

    tokio::spawn(async move {
        match file_bridge::client_push_file(
            cfg.server_ip,
            cfg.port,
            cfg.password,
            cfg.screen_name,
            path,
            bridge,
        )
        .await
        {
            Ok(msg) => client_ref.log(format!("File Bridge: {msg}")),
            Err(err) => client_ref.log(format!("[Error] File Bridge: {err}")),
        }
    });

    Ok(format!("Streaming '{fname}' to Host"))
}

#[tauri::command]
async fn client_accept_file_offer(
    state: State<'_, AppState>,
    transfer_id: u64,
) -> Result<(), String> {
    let offer = state
        .file_bridge
        .take_incoming_offer(transfer_id)
        .ok_or_else(|| "Offer expired or already handled".to_string())?;
    let cfg = state.config.read().client.clone();
    let bridge = Arc::clone(&state.file_bridge);
    let client_ref = Arc::clone(&state.client);
    client_ref.log(format!("FILE BRIDGE // RECEIVING '{}' FROM HOST...", offer.filename));

    tokio::spawn(async move {
        match file_bridge::client_pull_file(
            cfg.server_ip,
            cfg.port,
            cfg.password,
            offer.transfer_id,
            offer.filename.clone(),
            offer.size,
            bridge,
        )
        .await
        {
            Ok(p) => client_ref.log(format!("FILE BRIDGE // VERIFIED & SAVED: {}", p.display())),
            Err(e) => client_ref.log(format!("FILE BRIDGE ERR // {e}")),
        }
    });
    Ok(())
}

#[tauri::command]
fn client_decline_file_offer(state: State<'_, AppState>, transfer_id: u64) {
    let _ = state.file_bridge.take_incoming_offer(transfer_id);
}

#[tauri::command]
fn get_file_transfers(state: State<'_, AppState>) -> (Vec<TransferRecord>, Vec<IncomingFileOffer>) {
    (
        state.file_bridge.list_transfers(),
        state.file_bridge.list_incoming_offers(),
    )
}

#[tauri::command]
fn clear_completed_transfers(state: State<'_, AppState>) {
    state.file_bridge.clear_completed();
}

#[tauri::command]
fn open_received_folder() -> Result<(), String> {
    let dir = platform::default_receive_dir();
    platform::open_folder_in_os(&dir)
}

// ==================== FRAMELESS WINDOW CONTROLS ====================

#[tauri::command]
fn win_minimize(app: AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.minimize();
    }
}

#[tauri::command]
fn win_toggle_maximize(app: AppHandle) -> bool {
    if let Some(w) = app.get_webview_window("main") {
        let is_max = w.is_maximized().unwrap_or(false);
        if is_max {
            let _ = w.unmaximize();
            return false;
        } else {
            let _ = w.maximize();
            return true;
        }
    }
    false
}

#[tauri::command]
fn win_hide_to_tray(app: AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.hide();
    }
}

#[tauri::command]
async fn win_close(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.host.stop().await;
    state.client.disconnect().await;
    win_service::notify_gui_stopped();
    app.exit(0);
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--service") {
        win_service::run_windows_service();
        return;
    }
    if args.iter().any(|a| a == "--input-agent") {
        let parent_pid = args
            .windows(2)
            .find(|w| w[0] == "--parent-pid")
            .and_then(|w| w[1].parse::<u32>().ok());
        win_service::run_input_agent(parent_pid);
        return;
    }

    webview2_loader::init();
    tracing_subscriber::fmt::init();

    let launched_autostart = args.iter().any(|a| a == "--autostart");
    let duplicate_instance = platform::check_already_running();

    // Prevent WebView2 HRESULT(0x800700AA) "resource in use" crash when a second instance
    // launches alongside an existing instance (e.g. different Admin/non-Admin elevation).
    if duplicate_instance {
        let iso_dir = std::env::temp_dir()
            .join("TikusHub")
            .join(format!("wv2_instance_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&iso_dir);
        std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", &iso_dir);
    }
    let brand = load_brand_config();
    let brand_icon_url = brand_icon_data_url(&brand);
    let (brand_icon_bytes, _) = load_brand_icon_bytes(&brand);
    let mut cfg = load_config();
    let bounds = platform::get_virtual_screen_bounds();
    cfg.host.host_screen.width = bounds.width;
    cfg.host.host_screen.height = bounds.height;

    let should_auto_activate = launched_autostart || cfg.auto_start_in_tray;
    let should_start_hidden = launched_autostart;

    let shared_cfg = Arc::new(RwLock::new(cfg));
    let host_engine = Arc::new(HostEngine::new());
    let client_engine = Arc::new(ClientEngine::new());
    let file_bridge_state = Arc::new(FileBridgeState::new());
    let clip_bridge_state = Arc::new(ClipboardBridgeState::new());

    if duplicate_instance {
        let warn = "[Warning] Another TikusHub instance is already running (check System Tray). Binding the same port will conflict.";
        host_engine.log(warn);
        client_engine.log(warn);
    }

    let state = AppState {
        config: Arc::clone(&shared_cfg),
        brand: brand.clone(),
        brand_icon_url,
        host: Arc::clone(&host_engine),
        client: Arc::clone(&client_engine),
        file_bridge: Arc::clone(&file_bridge_state),
        clip_bridge: Arc::clone(&clip_bridge_state),
    };

    let tray_tooltip = if brand.tray_tooltip.is_empty() {
        brand.app_name.clone()
    } else {
        brand.tray_tooltip.clone()
    };
    let window_title = brand.window_title.clone();
    let cfg_for_setup = Arc::clone(&shared_cfg);
    let host_for_setup = Arc::clone(&host_engine);
    let client_for_setup = Arc::clone(&client_engine);
    let bridge_for_setup = Arc::clone(&file_bridge_state);
    let clip_for_setup = Arc::clone(&clip_bridge_state);
    let host_for_tray = Arc::clone(&host_engine);
    let client_for_tray = Arc::clone(&client_engine);

    tauri::Builder::default()
        .manage(state)
        .setup(move |app| {
            // Claim ownership from any pre-login standby client running inside `--input-agent`,
            // and keep ownership alive if the service is installed/restarted while the GUI is open.
            let _ = win_service::notify_gui_takeover();
            let _ = std::thread::Builder::new()
                .name("gui-agent-keepalive".into())
                .spawn(|| loop {
                    std::thread::sleep(std::time::Duration::from_secs(3));
                    let _ = win_service::notify_gui_takeover();
                });

            // Remove tao's default foreground-only keyboard Raw Input registration so the
            // WebView/UI thread doesn't process unused WM_INPUT keyboard floods while visible.
            platform::disable_tao_keyboard_raw_input();

            let custom_icon = Image::from_bytes(&brand_icon_bytes).ok();

            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_title(&window_title);
                if let Some(ref ic) = custom_icon {
                    let _ = w.set_icon(ic.clone());
                }
                if should_start_hidden {
                    let _ = w.hide();
                }
            }

            let show_i = MenuItem::with_id(app, "show", "Show Interface", true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_i, &quit_i])?;

            let h_quit = Arc::clone(&host_for_tray);
            let c_quit = Arc::clone(&client_for_tray);

            let mut tray_builder = TrayIconBuilder::new()
                .menu(&menu)
                .tooltip(&tray_tooltip)
                .on_menu_event(move |app, event| match event.id.as_ref() {
                    "show" => {
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.unminimize();
                            let _ = w.set_focus();
                        }
                    }
                    "quit" => {
                        let h = Arc::clone(&h_quit);
                        let c = Arc::clone(&c_quit);
                        let app_handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            h.stop().await;
                            c.disconnect().await;
                            win_service::notify_gui_stopped();
                            app_handle.exit(0);
                        });
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.unminimize();
                            let _ = w.set_focus();
                        }
                    }
                });

            if let Some(ic) = custom_icon.or_else(|| app.default_window_icon().cloned()) {
                tray_builder = tray_builder.icon(ic);
            }
            let _ = tray_builder.build(app);

            if should_auto_activate {
                let cfg_ref = Arc::clone(&cfg_for_setup);
                let host_ref = Arc::clone(&host_for_setup);
                let client_ref = Arc::clone(&client_for_setup);
                let bridge_ref = Arc::clone(&bridge_for_setup);
                let clip_ref = Arc::clone(&clip_for_setup);
                tauri::async_runtime::spawn(async move {
                    let mode = cfg_ref.read().mode.clone();
                    match mode {
                        AppMode::Host => {
                            let _ = host_ref.start(cfg_ref, bridge_ref, clip_ref).await;
                        }
                        AppMode::Client => {
                            let ccfg = cfg_ref.read().client.clone();
                            let _ = client_ref.connect(ccfg, bridge_ref, clip_ref).await;
                        }
                    }
                });
            }

            Ok(())
        })
        .on_window_event(move |window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let min_tray = shared_cfg.read().host.minimize_to_tray;
                if min_tray {
                    let _ = window.hide();
                    api.prevent_close();
                } else {
                    win_service::notify_gui_stopped();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_brand_config,
            get_brand_icon_data_url,
            get_config,
            get_config_path,
            get_local_ips,
            is_admin,
            restart_as_admin,
            log_activity,
            register_firewall_rule,
            get_service_status,
            install_lockscreen_service,
            uninstall_lockscreen_service,
            get_startup_enabled,
            set_auto_start_in_tray,
            get_local_screen_info,
            refresh_host_resolution,
            save_app_config,
            start_host,
            stop_host,
            toggle_cursor_lock,
            get_host_status,
            connect_client,
            disconnect_client,
            get_client_status,
            sync_client_resolution,
            host_pick_and_send_file,
            client_pick_and_send_file,
            client_accept_file_offer,
            client_decline_file_offer,
            get_file_transfers,
            clear_completed_transfers,
            open_received_folder,
            win_minimize,
            win_toggle_maximize,
            win_hide_to_tray,
            win_close,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

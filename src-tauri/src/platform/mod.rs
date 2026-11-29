use crate::keycodes::CanonicalKey;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "linux")]
mod linux;

#[derive(Debug, Clone, Copy)]
pub struct ScreenBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub enum CapturedInput {
    /// Absolute screen coordinate probe emitted by the Host mouse hook when local (`!remote_active`).
    EdgeProbe { x: i32, y: i32 },
    /// Relative hardware mouse delta emitted by Raw Input (or X11 grab) when remote (`remote_active`).
    RawDelta { dx: i32, dy: i32 },
    MouseButton { button: u8, pressed: bool },
    MouseScroll { dx: i32, dy: i32 },
    Key { key: CanonicalKey, pressed: bool },
}

pub struct CaptureHandle {
    remote_active: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    #[cfg(target_os = "windows")]
    hook_thread_id: Arc<std::sync::atomic::AtomicU32>,
    #[cfg(target_os = "windows")]
    raw_thread_id: Arc<std::sync::atomic::AtomicU32>,
}

impl CaptureHandle {
    pub fn set_remote_active(&self, active: bool) {
        let prev = self.remote_active.swap(active, Ordering::SeqCst);
        #[cfg(target_os = "windows")]
        {
            if active && !prev {
                windows::clear_remote_pressed_vks();
                windows::defocus_own_window_if_foreground();
                hide_cursor_corner();
            } else if !active && prev {
                windows::clear_remote_pressed_vks();
                windows::release_focus_sink();
            }
        }
        let _ = prev;
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        #[cfg(target_os = "windows")]
        {
            windows::release_focus_sink();
            windows::wake_and_stop_thread(self.hook_thread_id.load(Ordering::SeqCst));
            windows::wake_and_stop_thread(self.raw_thread_id.load(Ordering::SeqCst));
        }
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// RAII keep-awake guard that prevents OS display sleep and idle screen lock
/// while a Client is connected. Automatically releases sleep inhibition on drop.
pub struct KeepAwakeGuard {
    stop_flag: Arc<AtomicBool>,
}

impl KeepAwakeGuard {
    pub fn start() -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let _ = std::thread::Builder::new()
            .name("tikushub-keep-awake".into())
            .spawn(move || {
                #[cfg(target_os = "windows")]
                windows::run_keep_awake_loop(stop_clone);
                #[cfg(target_os = "linux")]
                linux::run_keep_awake_loop(stop_clone);
            });
        Self { stop_flag }
    }
}

impl Drop for KeepAwakeGuard {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
    }
}

pub fn pulse_keep_awake() {
    #[cfg(target_os = "windows")]
    windows::pulse_keep_awake();
    #[cfg(target_os = "linux")]
    linux::pulse_keep_awake();
}

/// Wakes a dimmed display, unhides the OS cursor via a relative nudge, and positions it
/// cleanly at the normalized entry coordinate on ScreenEnter.
pub fn wake_display_and_cursor(norm_x: f32, norm_y: f32) {
    pulse_keep_awake();
    #[cfg(target_os = "windows")]
    windows::wake_display_and_cursor(norm_x, norm_y);
    #[cfg(target_os = "linux")]
    linux::inject_mouse_move_norm(norm_x, norm_y, 0, 0);
}

pub fn get_virtual_screen_bounds() -> ScreenBounds {
    #[cfg(target_os = "windows")]
    {
        windows::get_virtual_screen_bounds()
    }
    #[cfg(target_os = "linux")]
    {
        linux::get_virtual_screen_bounds()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        ScreenBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }
    }
}

pub fn move_cursor_abs(x: i32, y: i32) {
    #[cfg(target_os = "windows")]
    windows::move_cursor_abs(x, y);
    #[cfg(target_os = "linux")]
    linux::move_cursor_abs(x, y);
}

/// Moves OS cursor to extreme bottom-right pixel to hide it visually WITHOUT locking local mouse.
pub fn hide_cursor_corner() {
    let b = get_virtual_screen_bounds();
    let max_x = b.x + b.width as i32 - 1;
    let max_y = b.y + b.height as i32 - 1;
    move_cursor_abs(max_x, max_y);
}

/// Client-side cursor hide that routes through the Windows Lock-Screen Service agent when active.
pub fn inject_hide_cursor_corner() {
    #[cfg(target_os = "windows")]
    windows::inject_hide_cursor_corner();
    #[cfg(not(target_os = "windows"))]
    hide_cursor_corner();
}

pub fn inject_mouse_move_norm(norm_x: f32, norm_y: f32, dx: i32, dy: i32) {
    #[cfg(target_os = "windows")]
    windows::inject_mouse_move_norm(norm_x, norm_y, dx, dy);
    #[cfg(target_os = "linux")]
    linux::inject_mouse_move_norm(norm_x, norm_y, dx, dy);
}

pub fn inject_mouse_button(button: u8, pressed: bool) {
    #[cfg(target_os = "windows")]
    windows::inject_mouse_button(button, pressed);
    #[cfg(target_os = "linux")]
    linux::inject_mouse_button(button, pressed);
}

pub fn inject_mouse_scroll(dx: i32, dy: i32) {
    #[cfg(target_os = "windows")]
    windows::inject_mouse_scroll(dx, dy);
    #[cfg(target_os = "linux")]
    linux::inject_mouse_scroll(dx, dy);
}

pub fn inject_key(key: CanonicalKey, pressed: bool) -> bool {
    #[cfg(target_os = "windows")]
    {
        windows::inject_key(key, pressed)
    }
    #[cfg(target_os = "linux")]
    {
        linux::inject_key(key, pressed)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = (key, pressed);
        true
    }
}

pub fn disable_tao_keyboard_raw_input() {
    #[cfg(target_os = "windows")]
    windows::disable_tao_keyboard_raw_input();
}

pub fn defocus_own_window_if_foreground() {
    #[cfg(target_os = "windows")]
    windows::defocus_own_window_if_foreground();
}

pub fn release_focus_sink() {
    #[cfg(target_os = "windows")]
    windows::release_focus_sink();
}

pub fn is_foreground_window_elevated() -> bool {
    #[cfg(target_os = "windows")]
    {
        windows::is_foreground_window_elevated()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

pub fn refresh_capture_bounds() {
    #[cfg(target_os = "windows")]
    windows::refresh_capture_bounds();
}

pub fn start_capture<F, P, L>(
    on_input: F,
    on_panic: P,
    on_toggle_lock: L,
) -> anyhow::Result<CaptureHandle>
where
    F: Fn(CapturedInput) + Send + Sync + 'static,
    P: Fn() + Send + Sync + 'static,
    L: Fn() + Send + Sync + 'static,
{
    let remote_active = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::new(AtomicBool::new(false));

    #[cfg(target_os = "windows")]
    {
        let (hook_thread_id, raw_thread_id) = windows::start_hook_thread(
            Arc::clone(&remote_active),
            Arc::clone(&stop_flag),
            Arc::new(on_input),
            Arc::new(on_panic),
            Arc::new(on_toggle_lock),
        )?;
        Ok(CaptureHandle {
            remote_active,
            stop_flag,
            hook_thread_id,
            raw_thread_id,
        })
    }

    #[cfg(target_os = "linux")]
    {
        linux::start_capture_thread(
            Arc::clone(&remote_active),
            Arc::clone(&stop_flag),
            Arc::new(on_input),
            Arc::new(on_panic),
            Arc::new(on_toggle_lock),
        )?;
        Ok(CaptureHandle {
            remote_active,
            stop_flag,
        })
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = (on_input, on_panic, on_toggle_lock);
        Ok(CaptureHandle {
            remote_active,
            stop_flag,
        })
    }
}

pub fn get_local_ips() -> Vec<String> {
    let mut ips = Vec::new();
    if let Ok(ifaces) = local_ip_address::list_afinet_netifas() {
        for (_name, ip) in ifaces {
            if let std::net::IpAddr::V4(v4) = ip {
                if !v4.is_loopback() && !v4.is_link_local() {
                    let s = v4.to_string();
                    if !ips.contains(&s) {
                        ips.push(s);
                    }
                }
            }
        }
    }
    if ips.is_empty() {
        if let Ok(std::net::IpAddr::V4(v4)) = local_ip_address::local_ip() {
            ips.push(v4.to_string());
        }
    }
    ips
}

pub fn get_clipboard_sequence() -> u32 {
    #[cfg(target_os = "windows")]
    {
        windows::get_clipboard_sequence()
    }
    #[cfg(not(target_os = "windows"))]
    {
        0
    }
}

#[allow(dead_code)]
pub fn get_clipboard_text_reliable() -> Option<String> {
    for attempt in 0..8 {
        if let Ok(mut cb) = arboard::Clipboard::new() {
            match cb.get_text() {
                Ok(text) => return Some(text),
                Err(arboard::Error::ContentNotAvailable) => return None,
                Err(_) => {}
            }
        }
        if attempt < 7 {
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    None
}

#[allow(dead_code)]
pub fn set_clipboard_text_reliable(text: &str) -> bool {
    for attempt in 0..8 {
        if let Ok(mut cb) = arboard::Clipboard::new() {
            if cb.set_text(text.to_string()).is_ok() {
                return true;
            }
        }
        if attempt < 7 {
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    false
}

pub fn is_running_as_admin() -> bool {
    #[cfg(target_os = "windows")]
    {
        windows::is_running_as_admin()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

pub fn relaunch_as_admin() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        windows::relaunch_as_admin()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err("Administrator relaunch is Windows-only.".into())
    }
}

pub fn register_firewall_rule(port: u16) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        windows::register_firewall_rule(port)
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(format!(
            "Automatic Windows Firewall registration is Windows-only (allow UDP port {port} via ufw/firewalld)."
        ))
    }
}

pub fn get_os_startup_enabled() -> bool {
    #[cfg(target_os = "windows")]
    {
        windows::get_windows_startup()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

pub fn set_os_startup_enabled(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        windows::set_windows_startup(enabled)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = enabled;
        Ok(())
    }
}

/// Attempts to acquire a named OS mutex for single-instance detection.
/// Returns `true` if another TikusHub instance is already running.
pub fn check_already_running() -> bool {
    #[cfg(target_os = "windows")]
    {
        windows::check_already_running()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

pub fn pick_file_dialog(title: &str) -> Option<std::path::PathBuf> {
    #[cfg(target_os = "windows")]
    {
        windows::pick_file_dialog(title)
    }
    #[cfg(target_os = "linux")]
    {
        linux::pick_file_dialog(title)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = title;
        None
    }
}

pub fn default_receive_dir() -> std::path::PathBuf {
    let dir = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| std::path::PathBuf::from(h).join("Downloads").join("tikusHub"))
        .unwrap_or_else(|| crate::config::portable_base_dir().join("received"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn open_folder_in_os(path: &std::path::Path) -> Result<(), String> {
    let _ = std::fs::create_dir_all(path);
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer.exe")
            .arg(path)
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = path;
        Ok(())
    }
}

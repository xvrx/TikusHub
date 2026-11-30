use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

pub const DEFAULT_PORT: u16 = 24800;

const DEFAULT_BRAND_JSON: &str = include_str!("../../ui/brand.json");
const DEFAULT_BRAND_ICON_PNG: &[u8] = include_bytes!("../../ui/brand-icon.png");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrandFonts {
    pub mono: String,
    pub display: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrandConfig {
    pub app_name: String,
    pub window_title: String,
    #[serde(default)]
    pub tray_tooltip: String,
    #[serde(default)]
    pub icon_path: Option<String>,
    pub fonts: BrandFonts,
    pub theme: HashMap<String, String>,
}

pub fn portable_base_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

pub fn load_brand_config() -> BrandConfig {
    let external_path = portable_base_dir().join("brand.json");
    if let Ok(raw) = std::fs::read_to_string(&external_path) {
        if let Ok(cfg) = serde_json::from_str::<BrandConfig>(&raw) {
            return cfg;
        }
    }
    serde_json::from_str(DEFAULT_BRAND_JSON).expect("valid embedded ui/brand.json")
}

/// Loads custom brand icon bytes from `brand.icon_path` next to the executable,
/// falling back to the embedded preprocessed `brand-icon.png`.
pub fn load_brand_icon_bytes(brand: &BrandConfig) -> (Vec<u8>, &'static str) {
    if let Some(rel) = brand.icon_path.as_deref() {
        let trimmed = rel.trim();
        if !trimmed.is_empty() {
            let candidate = {
                let p = PathBuf::from(trimmed);
                if p.is_absolute() {
                    p
                } else {
                    portable_base_dir().join(p)
                }
            };
            if let Ok(bytes) = std::fs::read(&candidate) {
                let mime = detect_image_mime(&bytes);
                return (bytes, mime);
            }
        }
    }
    (DEFAULT_BRAND_ICON_PNG.to_vec(), "image/png")
}

pub fn brand_icon_data_url(brand: &BrandConfig) -> String {
    let (bytes, mime) = load_brand_icon_bytes(brand);
    format!("data:{mime};base64,{}", encode_base64(&bytes))
}

fn detect_image_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.starts_with(b"RIFF") && bytes.len() > 12 && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        "image/x-icon"
    } else {
        "image/png"
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(((input.len() + 2) / 3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i] as u32;
        let b1 = if i + 1 < input.len() { input[i + 1] as u32 } else { 0 };
        let b2 = if i + 2 < input.len() { input[i + 2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AppMode {
    Host,
    Client,
}

impl Default for AppMode {
    fn default() -> Self {
        Self::Host
    }
}

fn default_mouse_sensitivity() -> f64 {
    1.6
}

fn default_mouse_acceleration() -> f64 {
    0.35
}

fn default_mouse_smoothing() -> f64 {
    0.0
}

fn default_scroll_sensitivity() -> f64 {
    1.0
}

fn default_true() -> bool {
    true
}

fn default_retry_interval_secs() -> u32 {
    3
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhitelistedClient {
    pub id: String,
    pub name: String,
    pub host_or_ip: String,
    /// Canvas X position in logical layout units
    pub x: f64,
    /// Canvas Y position in logical layout units
    pub y: f64,
    pub width: u32,
    pub height: u32,
    /// Optional per-client dead corner margin in pixels
    pub dead_corner_px: Option<u32>,
    pub enabled: bool,
    /// Per-client pointer speed multiplier (raw HID counts -> pixels). Default 1.6x.
    #[serde(default = "default_mouse_sensitivity")]
    pub mouse_sensitivity: f64,
    /// Per-client velocity-based acceleration curve (0.0 = linear 1:1, 0.35 = Windows-like EPP).
    #[serde(default = "default_mouse_acceleration")]
    pub mouse_acceleration: f64,
    /// Per-client EMA smoothing factor (0.0 = raw zero-latency, up to 0.8).
    #[serde(default = "default_mouse_smoothing")]
    pub mouse_smoothing: f64,
    /// Per-client scroll wheel speed multiplier.
    #[serde(default = "default_scroll_sensitivity")]
    pub scroll_sensitivity: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostScreenLayout {
    pub x: f64,
    pub y: f64,
    pub width: u32,
    pub height: u32,
}

impl Default for HostScreenLayout {
    fn default() -> Self {
        Self {
            x: 200.0,
            y: 120.0,
            width: 1920,
            height: 1080,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostConfig {
    pub port: u16,
    pub password: Option<String>,
    pub dead_corner_px: u32,
    #[serde(default)]
    pub switch_delay_ms: u32,
    pub clipboard_sync: bool,
    pub panic_hotkey: String,
    #[serde(default)]
    pub minimize_to_tray: bool,
    pub host_screen: HostScreenLayout,
    pub clients: Vec<WhitelistedClient>,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            password: None,
            dead_corner_px: 24,
            switch_delay_ms: 0,
            clipboard_sync: true,
            panic_hotkey: "Ctrl+Alt+Home".to_string(),
            minimize_to_tray: false,
            host_screen: HostScreenLayout::default(),
            clients: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TransportMode {
    Udp,
    Tcp,
    Auto,
}

impl Default for TransportMode {
    fn default() -> Self {
        Self::Udp
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientConfig {
    pub server_ip: String,
    pub port: u16,
    pub password: Option<String>,
    pub screen_name: String,
    pub clipboard_sync: bool,
    #[serde(default = "default_true")]
    pub auto_reconnect: bool,
    /// Prevents Windows display sleep / screen lock while connected as a Client.
    #[serde(default = "default_true")]
    pub keep_awake: bool,
    /// Transport protocol: UDP (default, lowest latency), TCP (fallback), or Auto (UDP -> TCP).
    #[serde(default)]
    pub transport: TransportMode,
    /// Automatically accept incoming files from Host into Downloads\tikusHub.
    #[serde(default = "default_true")]
    pub auto_accept_files: bool,
    /// Seconds between automatic connection retry attempts when disconnected/rejected.
    #[serde(default = "default_retry_interval_secs")]
    pub retry_interval_secs: u32,
}

impl Default for ClientConfig {
    fn default() -> Self {
        let local_name = hostname::get()
            .ok()
            .and_then(|s| s.into_string().ok())
            .unwrap_or_else(|| "client-pc".to_string());
        Self {
            server_ip: "127.0.0.1".to_string(),
            port: DEFAULT_PORT,
            password: None,
            screen_name: local_name,
            clipboard_sync: true,
            auto_reconnect: true,
            keep_awake: true,
            transport: TransportMode::Udp,
            auto_accept_files: true,
            retry_interval_secs: default_retry_interval_secs(),
        }
    }
}

fn default_lang() -> String {
    "en".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub mode: AppMode,
    #[serde(default = "default_lang")]
    pub language: String,
    #[serde(default)]
    pub auto_start_in_tray: bool,
    pub host: HostConfig,
    pub client: ClientConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            mode: AppMode::default(),
            language: default_lang(),
            auto_start_in_tray: false,
            host: HostConfig::default(),
            client: ClientConfig::default(),
        }
    }
}

pub fn portable_config_path() -> PathBuf {
    portable_base_dir().join("tikushub.config.json")
}

pub fn load_config() -> AppConfig {
    let path = portable_config_path();
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(cfg) = serde_json::from_str::<AppConfig>(&raw) {
            return cfg;
        }
    }
    // Seamless fallback read for previous synergy-udp.config.json
    let legacy = portable_base_dir().join("synergy-udp.config.json");
    if let Ok(raw) = std::fs::read_to_string(&legacy) {
        if let Ok(cfg) = serde_json::from_str::<AppConfig>(&raw) {
            return cfg;
        }
    }
    AppConfig::default()
}

pub fn save_config(cfg: &AppConfig) -> anyhow::Result<()> {
    let path = portable_config_path();
    let json = serde_json::to_string_pretty(cfg)?;
    std::fs::write(path, json)?;
    Ok(())
}

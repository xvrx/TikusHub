# TikusHub

Portable, zero-install cross-device KVM & TCP File Transfer Bridge built with **Rust + Tauri v2** (optimized for **Windows**, cross-platform ready for **Linux X11**).

### Read the Story
- **English:** [Why TikusHub Exists: Surviving the Underpowered Corporate Laptop Era](docs/story-en.md)
- **Bahasa Indonesia:** [Kisah di Balik TikusHub: Bertahan Hidup di Era Laptop Kantor Spek Pas-Pasan](docs/story-id.md)

## Key Features
- **Single-EXE Portable:** `WebView2Loader.dll` is bundled inside `tikusHub.exe`; settings save beside the executable in `tikushub.config.json`.
- **Dual UDP + TCP KVM Transport (Default Port `24800`):** Ultra-low-latency UDP with optional `TCP_NODELAY` or `Auto` fallback on the exact same port.
- **Streaming TCP File Transfer Bridge:** Right-click any online client (or send from Client to Host) to stream files in 64 KB chunks over LAN TCP with live progress and SHA-256 verification — no SMB, no SharePoint.
- **Per-Client Mouse Profiles:** Tune sensitivity, velocity acceleration, smoothing, and scroll speed individually for every client in real time.
- **Windows Optimizations:** Multi-monitor virtual desktop bounds, Raw Input hidden-cursor capture, native VK + scancode + extended key injection, anti-stale `GetClipboardSequenceNumber` clipboard sync, Client keep-awake, single-instance detection, Activity Log diagnostics, and one-click Windows Firewall rule registration.
- **Bilingual & Brandable HUD:** Switch between **English** and **Bahasa Indonesia** (`EN | ID`), and customize name, colors, fonts, and icon via `brand.json` + `brand-icon.png`.

## Build (Windows)

```powershell
.\build-portable.ps1
```

Outputs a ready-to-run standalone package in `portable/tikusHub.exe`.

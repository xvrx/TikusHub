# Why TikusHub Exists: Surviving the Underpowered Corporate Laptop Era

## Chapter 1: The 500 MB Browser Tab vs. Your Company Laptop

It is 10:15 AM on a Tuesday. Your company-issued laptop — a thin, politely thermal-throttled machine already carrying three endpoint security agents, a VPN daemon, and an IT telemetry service — is fighting for its life.

All you asked it to do was run the bare minimum required for modern office work:
- Two moderately large **Excel** workbooks with lookup formulas,
- **Microsoft Teams** idling like it is rendering a Pixar film,
- **YouTube** or a technical reference video in the background, and
- A modern Chromium browser where **a single web app tab casually consumes 350 to 500 MB of RAM**.

Open ten tabs and your memory hits 96%. The cooling fan spins up to jet-engine RPM, scrolling turns into a slideshow, and switching back to Excel triggers a four-second freeze while Windows frantically pages memory to disk.

The hardware is underpowered, the modern software stack is wildly RAM-inefficient, and yet every single one of those apps is non-negotiable for getting your job done.

---

## Chapter 2: The Two-Machine Workaround — And Its Hidden Friction

Eventually, anyone in this position discovers the most pragmatic workaround: **split the workload across two devices**.

Keep the corporate laptop strictly focused on the locked-down work apps (Excel, VPN, corporate portals), and offload the RAM-hungry browser tabs, documentation, YouTube, notes, or personal compute onto a second laptop or desktop sitting right beside it.

In theory, it doubles your productivity. In practice, two subtle annoyances immediately chip away at your sanity:

1. **Desk Gymnastics:** Constantly reaching back and forth between two keyboards and two mice, accidentally typing an email into the wrong machine, and re-typing URLs or snippets because clipboards do not cross physical gaps.
2. **Moving a File 20 Centimeters Shouldn't Require a Cloud Round-Trip:**
   Suppose you need a 150 MB spreadsheet, dataset, or screen recording from Device A onto Device B — sitting literally inches apart on the same Wi-Fi or LAN.
   - Try **Windows SMB file sharing**? On most corporate or managed networks, **SMB (port 445) is blocked outright**.
   - Even when it isn't blocked, **Windows insists on treating power users like they cannot be trusted with networking**: hiding simple LAN sharing behind "Public vs. Private Network" toggles, cryptic credential dialogs that reject valid local passwords, silently failing firewall rules, and half-retired sharing wizards.
   - Give up and upload the file to **Microsoft SharePoint or OneDrive**? Now you are waiting minutes for a painfully slow corporate cloud upload, refreshing a web portal, and downloading it back down across the internet just to move bytes across your own desk.

---

## Chapter 3: Enter TikusHub

**TikusHub** was built for this exact reality: a zero-install, portable, cross-device bridge written in **Rust + Tauri** that turns two (or more) machines into one fluid workspace — without asking IT for an installer or fighting Windows networking wizards.

### What Makes It Practical on Real Workdays

- **Truly Portable (Single `.exe`, Zero Installation):**
  No MSI installer, no registry clutter, no separate DLL hunting (`WebView2Loader.dll` is bundled right inside the binary). Drop `tikusHub.exe` into any folder or USB drive — its configuration (`tikushub.config.json`) lives right next to the executable.
- **Seamless Mouse & Keyboard Sharing Over UDP (With TCP Fallback):**
  Move your cursor past the edge of your Host monitor and both mouse and keyboard switch instantaneously to your second machine. UDP keeps cursor latency razor-low; if a strict network blocks UDP, switch the Client to **TCP** or **Auto** on the exact same port (`24800`).
- **Tuned for Real Monitors & Real Mice:**
  Drag your screens on the visual **Screen Layout** canvas to define active borders and **Dead Corners** (so clicking a window's `X` button never accidentally throws your mouse onto the other laptop). Tune per-client sensitivity, acceleration, smoothing, and scroll speed live so a 4K external monitor and a 1080p laptop feel equally natural.
- **Anti-Stale Clipboard Sync:**
  Copy on one machine, paste on the other. TikusHub watches Windows' native clipboard sequence number (`GetClipboardSequenceNumber`) with retry backoff so fresh copies are synced immediately without ever being overwritten by stale text.
- **Keep-Awake for the Secondary Machine:**
  No more sliding your mouse over to a sleeping or locked second screen. Clients stay awake while connected and automatically wake/unhide the cursor the moment control enters.
- **Built-In TCP File Transfer Bridge (No SMB, No SharePoint):**
  Need to send a file across your desk? Right-click any online client on the Host (or click **Send File to Host** on the Client), pick your file, and stream it directly over LAN TCP in 64 KB chunks with live speed readouts and automatic **SHA-256 integrity verification**. Files land cleanly in `Downloads\tikusHub` — zero storage limits, zero cloud lag, zero Windows sharing headaches.
- **Safe & Unobtrusive:**
  - Press **`Ctrl+Alt+Home`** (*Panic*) anytime to snap control straight back to Host.
  - Press **`ScrollLock`** (*Lock*) to keep the cursor inside your current screen when working near edges.
  - Toggle **Startup Tray** to automatically launch minimized in the system tray with your saved configuration.
  - Built-in **English** and **Bahasa Indonesia** UI, plus decoupled branding (`brand.json` + `brand-icon.png`).

---

## Quick Start

1. **On your primary PC (Host):**
   - Run `tikusHub.exe`, stay on **Host** mode, optionally set a password, and click **+ Add Client** with your second PC's IP or hostname (or `*` for any on a trusted LAN).
   - Drag the client box around the Host screen on the **Screen Layout** canvas until the cyan edge lights up.
   - Click **Register Firewall** (if Windows Firewall prompts/blocks) and press **Start Server**.
2. **On your second PC (Client):**
   - Run `tikusHub.exe`, switch to **Client**, enter the Host IP and port (`24800`), pick **UDP** (or **Auto**), and click **Connect**.
   - Move your mouse across the configured border — you now have one unified desk.

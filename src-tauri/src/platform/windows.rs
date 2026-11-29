use super::{CapturedInput, ScreenBounds};
use crate::keycodes::{from_windows, CanonicalKey};
use parking_lot::RwLock;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM,
    LRESULT, POINT, WPARAM,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId,
    OpenProcess, OpenProcessToken, SetThreadPriority, PROCESS_QUERY_LIMITED_INFORMATION,
    THREAD_PRIORITY_HIGHEST,
};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    VK_CONTROL, VK_HOME, VK_LCONTROL, VK_LMENU, VK_MENU, VK_RCONTROL, VK_RMENU, VK_SCROLL,
};
use windows_sys::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT,
    RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT, RIM_TYPEMOUSE,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetAncestor,
    GetCursorPos, GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindowThreadProcessId,
    PostMessageW, PostThreadMessageW, RegisterClassW, SetCursorPos, SetForegroundWindow,
    SetWindowsHookExW, ShowWindow, TranslateMessage, UnhookWindowsHookEx, GA_ROOTOWNER, HHOOK,
    HWND_MESSAGE, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLMHF_INJECTED, MSLLHOOKSTRUCT,
    MSG, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SW_HIDE, SW_SHOW, SW_SHOWNORMAL, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP,
    WM_INPUT, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SYSKEYDOWN, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RUN_REG_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_REG_VALUE: &str = "tikusHub";
const WM_APP_TAKE_FOCUS: u32 = WM_APP + 1;
const WM_APP_RELEASE_FOCUS: u32 = WM_APP + 2;

struct HookState {
    instance_id: u64,
    remote_active: Arc<AtomicBool>,
    on_input: Arc<dyn Fn(CapturedInput) + Send + Sync>,
    on_panic: Arc<dyn Fn() + Send + Sync>,
    on_toggle_lock: Arc<dyn Fn() + Send + Sync>,
    ctrl_down: AtomicBool,
    alt_down: AtomicBool,
    remote_pressed_vks: [AtomicBool; 256],
    vx: AtomicI32,
    vy: AtomicI32,
    vw: AtomicI32,
    vh: AtomicI32,
    last_abs_x: AtomicI32,
    last_abs_y: AtomicI32,
    has_last_abs: AtomicBool,
}

static HOOK_STATE: RwLock<Option<Arc<HookState>>> = RwLock::new(None);
static NEXT_HOOK_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);
static FOCUS_SINK_HWND: AtomicUsize = AtomicUsize::new(0);
static FOCUS_SINK_INIT: std::sync::Once = std::sync::Once::new();

pub fn get_virtual_screen_bounds() -> ScreenBounds {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw > 0 && vh > 0 {
            ScreenBounds {
                x: vx,
                y: vy,
                width: vw as u32,
                height: vh as u32,
            }
        } else {
            ScreenBounds {
                x: 0,
                y: 0,
                width: GetSystemMetrics(SM_CXSCREEN).max(640) as u32,
                height: GetSystemMetrics(SM_CYSCREEN).max(480) as u32,
            }
        }
    }
}

pub fn get_clipboard_sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Dedicated OS thread holding ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
/// while the Client is connected, plus periodic idle-timer reset every 25 seconds.
pub fn run_keep_awake_loop(stop_flag: Arc<AtomicBool>) {
    unsafe {
        SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
    }
    let mut ticks = 0u32;
    while !stop_flag.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(500));
        ticks += 1;
        if ticks >= 50 {
            ticks = 0;
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
            }
        }
    }
    unsafe {
        SetThreadExecutionState(ES_CONTINUOUS);
    }
}

pub fn pulse_keep_awake() {
    unsafe {
        SetThreadExecutionState(ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
    }
}

/// Wakes a dimmed/asleep display and ensures Windows shows the mouse cursor right away.
pub fn wake_display_and_cursor(norm_x: f32, norm_y: f32) {
    if crate::win_service::try_send_agent_command(crate::win_service::AgentCommand::WakeAndMove {
        norm_x,
        norm_y,
    }) {
        return;
    }
    unsafe {
        SetThreadExecutionState(ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
        // Tiny relative mouse nudge wakes display + unhides cursor if Windows hid it during idle
        let nudge = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 1,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        SendInput(1, &nudge, std::mem::size_of::<INPUT>() as i32);
    }
    let b = get_virtual_screen_bounds();
    let px = b.x + (norm_x.clamp(0.0, 1.0) * (b.width.saturating_sub(1)) as f32).round() as i32;
    let py = b.y + (norm_y.clamp(0.0, 1.0) * (b.height.saturating_sub(1)) as f32).round() as i32;
    move_cursor_abs(px, py);
    inject_mouse_move_norm(norm_x, norm_y, 0, 0);
}

pub fn inject_hide_cursor_corner() {
    if crate::win_service::try_send_agent_command(
        crate::win_service::AgentCommand::HideCursorCorner,
    ) {
        return;
    }
    let b = get_virtual_screen_bounds();
    move_cursor_abs(b.x + b.width as i32 - 1, b.y + b.height as i32 - 1);
}

pub fn move_cursor_abs(x: i32, y: i32) {
    unsafe {
        SetCursorPos(x, y);
    }
}

pub fn inject_mouse_move_norm(norm_x: f32, norm_y: f32, _dx: i32, _dy: i32) {
    if crate::win_service::try_send_agent_command(
        crate::win_service::AgentCommand::MouseMoveNorm { norm_x, norm_y },
    ) {
        return;
    }
    let abs_x = (norm_x.clamp(0.0, 1.0) * 65535.0).round() as i32;
    let abs_y = (norm_y.clamp(0.0, 1.0) * 65535.0).round() as i32;
    unsafe {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: abs_x,
                    dy: abs_y,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn inject_mouse_button(button: u8, pressed: bool) {
    if crate::win_service::try_send_agent_command(
        crate::win_service::AgentCommand::MouseButton { button, pressed },
    ) {
        return;
    }
    let (flag, mouse_data) = match (button, pressed) {
        (1, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (1, false) => (MOUSEEVENTF_LEFTUP, 0),
        (2, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (2, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (3, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (3, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (4, true) => (MOUSEEVENTF_XDOWN, 1),
        (4, false) => (MOUSEEVENTF_XUP, 1),
        (5, true) => (MOUSEEVENTF_XDOWN, 2),
        (5, false) => (MOUSEEVENTF_XUP, 2),
        _ => return,
    };
    unsafe {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: mouse_data,
                    dwFlags: flag,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn inject_mouse_scroll(dx: i32, dy: i32) {
    if crate::win_service::try_send_agent_command(
        crate::win_service::AgentCommand::MouseScroll { dx, dy },
    ) {
        return;
    }
    unsafe {
        if dy != 0 {
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: dy as u32,
                        dwFlags: MOUSEEVENTF_WHEEL,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
        }
        if dx != 0 {
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: dx as u32,
                        dwFlags: MOUSEEVENTF_HWHEEL,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
        }
    }
}

pub fn inject_key(key: CanonicalKey, pressed: bool) -> bool {
    if key.vk == 0 && key.scancode == 0 {
        return true;
    }
    if crate::win_service::try_send_agent_command(crate::win_service::AgentCommand::KeyEvent {
        key,
        pressed,
    }) {
        return true;
    }
    let mut flags = 0u32;
    if !pressed {
        flags |= KEYEVENTF_KEYUP;
    }
    if key.extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    unsafe {
        let scan = if key.scancode != 0 {
            key.scancode
        } else {
            MapVirtualKeyW(key.vk as u32, MAPVK_VK_TO_VSC) as u16
        };
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: key.vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) > 0
    }
}

pub fn is_running_as_admin() -> bool {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elev: TOKEN_ELEVATION = std::mem::zeroed();
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elev as *mut _ as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        CloseHandle(token);
        ok != 0 && elev.TokenIsElevated != 0
    }
}

/// Launches a fresh elevated (Administrator) instance of the current executable via UAC (`runas`).
pub fn relaunch_as_admin() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_w = to_wide(&exe.display().to_string());
    let verb = to_wide("runas");
    let res = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            exe_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res as isize) > 32 {
        Ok(())
    } else {
        Err("Administrator elevation was cancelled or denied by UAC.".into())
    }
}

static INSTANCE_MUTEX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// Detects if another TikusHub GUI instance is already running in this user session via
/// a named Win32 mutex (`ERROR_ALREADY_EXISTS` or `ERROR_ACCESS_DENIED` for elevated instances).
/// Headless `--service` and `--input-agent` processes never acquire this mutex, avoiding false positives.
pub fn check_already_running() -> bool {
    let mut duplicate = false;
    INSTANCE_MUTEX.get_or_init(|| unsafe {
        let name = to_wide("Local\\TikusHub_SingleInstance_Mutex");
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        let err = GetLastError();
        if err == ERROR_ALREADY_EXISTS || err == ERROR_ACCESS_DENIED {
            duplicate = true;
        }
        h as usize
    });
    duplicate
}

pub fn pick_file_dialog(title: &str) -> Option<std::path::PathBuf> {
    let mut file_buf = vec![0u16; 32768];
    let title_w = to_wide(title);
    let filter_w: Vec<u16> = "All Files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();

    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter_w.as_ptr();
    ofn.lpstrFile = file_buf.as_mut_ptr();
    ofn.nMaxFile = file_buf.len() as u32;
    ofn.lpstrTitle = title_w.as_ptr();
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;

    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok != 0 {
        let len = file_buf.iter().position(|&c| c == 0).unwrap_or(0);
        if len > 0 {
            let s = String::from_utf16_lossy(&file_buf[..len]);
            return Some(std::path::PathBuf::from(s));
        }
    }
    None
}

pub fn register_firewall_rule(port: u16) -> Result<String, String> {
    let del_legacy = "advfirewall firewall delete rule name=\"tikusHub\"";
    let del_udp = "advfirewall firewall delete rule name=\"tikusHub (UDP)\"";
    let del_tcp = "advfirewall firewall delete rule name=\"tikusHub (TCP)\"";
    let add_udp = format!(
        "advfirewall firewall add rule name=\"tikusHub (UDP)\" dir=in action=allow protocol=UDP localport={port} profile=any"
    );
    let add_tcp = format!(
        "advfirewall firewall add rule name=\"tikusHub (TCP)\" dir=in action=allow protocol=TCP localport={port} profile=any"
    );

    if is_running_as_admin() {
        for del in [del_legacy, del_udp, del_tcp] {
            let _ = Command::new("netsh")
                .raw_arg(del)
                .creation_flags(CREATE_NO_WINDOW)
                .output();
        }
        let out_u = Command::new("netsh")
            .raw_arg(&add_udp)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Failed to run netsh: {e}"))?;
        let out_t = Command::new("netsh")
            .raw_arg(&add_tcp)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Failed to run netsh: {e}"))?;
        if out_u.status.success() && out_t.status.success() {
            Ok(format!(
                "Registered Windows Firewall inbound UDP + TCP rules (tikusHub) for port {port}"
            ))
        } else {
            let err = format!(
                "{} {}",
                String::from_utf8_lossy(&out_u.stderr),
                String::from_utf8_lossy(&out_t.stderr)
            );
            Err(format!("netsh failed: {}", err.trim()))
        }
    } else {
        let cmdline = format!(
            "/C netsh {del_legacy} >nul 2>&1 & netsh {del_udp} >nul 2>&1 & netsh {del_tcp} >nul 2>&1 & netsh {add_udp} & netsh {add_tcp}"
        );
        let verb = to_wide("runas");
        let file = to_wide("cmd.exe");
        let params = to_wide(&cmdline);
        let res = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                params.as_ptr(),
                std::ptr::null(),
                SW_HIDE,
            )
        };
        if (res as isize) > 32 {
            Ok(format!(
                "UAC prompt launched to register Windows Firewall UDP + TCP rules (tikusHub) for port {port}"
            ))
        } else {
            Err("Administrator permission required (UAC cancelled or denied). Please run tikusHub as Administrator.".into())
        }
    }
}

pub fn get_windows_startup() -> bool {
    Command::new("reg")
        .args(["query", RUN_REG_KEY, "/v", RUN_REG_VALUE])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn set_windows_startup(enabled: bool) -> Result<(), String> {
    if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let val = format!("\"{}\" --autostart", exe.display());
        let out = Command::new("reg")
            .args(["add", RUN_REG_KEY, "/v", RUN_REG_VALUE, "/t", "REG_SZ", "/d", &val, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    } else {
        let _ = Command::new("reg")
            .args(["delete", RUN_REG_KEY, "/v", RUN_REG_VALUE, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        Ok(())
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Unregisters tao's default foreground-only HID keyboard Raw Input registration (`0x01, 0x06`)
/// so the main UI thread stops receiving unused `WM_INPUT` + `RedrawWindow` floods whenever
/// the TikusHub window is visible and focused.
pub fn disable_tao_keyboard_raw_input() {
    unsafe {
        let rid = RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x06,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: std::ptr::null_mut(),
        };
        let _ = RegisterRawInputDevices(&rid, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32);
    }
}

fn is_own_process_foreground(sink_hwnd: HWND) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() || fg == sink_hwnd {
            return false;
        }
        let my_pid = GetCurrentProcessId();
        let mut fg_pid: u32 = 0;
        GetWindowThreadProcessId(fg, &mut fg_pid);
        if fg_pid == my_pid {
            return true;
        }
        let root = GetAncestor(fg, GA_ROOTOWNER);
        if !root.is_null() && root != sink_hwnd {
            let mut root_pid: u32 = 0;
            GetWindowThreadProcessId(root, &mut root_pid);
            if root_pid == my_pid {
                return true;
            }
        }
        false
    }
}

/// Returns `true` if the current foreground window belongs to a higher-integrity (Administrator)
/// process while TikusHub itself is running non-elevated — in which case Windows UIPI blocks
/// `WH_KEYBOARD_LL` / `WH_MOUSE_LL` callbacks.
pub fn is_foreground_window_elevated() -> bool {
    if is_running_as_admin() {
        return false;
    }
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return false;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(fg, &mut pid);
        if pid == 0 || pid == GetCurrentProcessId() {
            return false;
        }
        let proc_h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc_h.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut token: HANDLE = std::ptr::null_mut();
        let tok_ok = OpenProcessToken(proc_h, TOKEN_QUERY, &mut token);
        if tok_ok == 0 {
            let denied = GetLastError() == ERROR_ACCESS_DENIED;
            CloseHandle(proc_h);
            return denied;
        }
        let mut elev: TOKEN_ELEVATION = std::mem::zeroed();
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elev as *mut _ as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        CloseHandle(token);
        CloseHandle(proc_h);
        ok != 0 && elev.TokenIsElevated != 0
    }
}

unsafe extern "system" fn focus_sink_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_APP_TAKE_FOCUS => {
            if is_own_process_foreground(hwnd) {
                ShowWindow(hwnd, SW_SHOW);
                SetForegroundWindow(hwnd);
            }
            return 0;
        }
        WM_APP_RELEASE_FOCUS => {
            ShowWindow(hwnd, SW_HIDE);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn ensure_focus_sink() -> HWND {
    FOCUS_SINK_INIT.call_once(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<usize>(1);
        let _ = std::thread::Builder::new()
            .name("win32-focus-sink".into())
            .spawn(move || unsafe {
                let class_name = to_wide("tikusHubFocusSink");
                let hinst = GetModuleHandleW(std::ptr::null());
                let wc = WNDCLASSW {
                    style: 0,
                    lpfnWndProc: Some(focus_sink_wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinst,
                    hIcon: std::ptr::null_mut(),
                    hCursor: std::ptr::null_mut(),
                    hbrBackground: std::ptr::null_mut(),
                    lpszMenuName: std::ptr::null(),
                    lpszClassName: class_name.as_ptr(),
                };
                RegisterClassW(&wc);

                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    class_name.as_ptr(),
                    class_name.as_ptr(),
                    WS_POPUP,
                    -32000,
                    -32000,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    hinst,
                    std::ptr::null(),
                );
                FOCUS_SINK_HWND.store(hwnd as usize, Ordering::SeqCst);
                let _ = tx.send(hwnd as usize);

                if !hwnd.is_null() {
                    let mut msg: MSG = std::mem::zeroed();
                    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    DestroyWindow(hwnd);
                }
            });
        let _ = rx.recv_timeout(Duration::from_millis(500));
    });
    FOCUS_SINK_HWND.load(Ordering::SeqCst) as HWND
}

/// If TikusHub's own UI window (WebView2) is currently focused on this machine, shift keyboard
/// focus onto our invisible off-screen tool sink so WebView2 immediately receives `WM_KILLFOCUS`
/// and cannot retain keyboard/IME/accelerator focus after control leaves this screen.
pub fn defocus_own_window_if_foreground() {
    let sink = ensure_focus_sink();
    if !sink.is_null() && is_own_process_foreground(sink) {
        unsafe {
            PostMessageW(sink, WM_APP_TAKE_FOCUS, 0, 0);
        }
    }
}

/// Hides the invisible off-screen focus sink when control returns to this screen.
pub fn release_focus_sink() {
    let sink = FOCUS_SINK_HWND.load(Ordering::SeqCst) as HWND;
    if !sink.is_null() {
        unsafe {
            PostMessageW(sink, WM_APP_RELEASE_FOCUS, 0, 0);
        }
    }
}

pub fn clear_remote_pressed_vks() {
    if let Some(state) = HOOK_STATE.read().as_ref() {
        for flag in &state.remote_pressed_vks {
            flag.store(false, Ordering::Relaxed);
        }
    }
}

pub fn refresh_capture_bounds() {
    if let Some(state) = HOOK_STATE.read().as_ref() {
        let b = get_virtual_screen_bounds();
        state.vx.store(b.x, Ordering::Relaxed);
        state.vy.store(b.y, Ordering::Relaxed);
        state.vw.store(b.width as i32, Ordering::Relaxed);
        state.vh.store(b.height as i32, Ordering::Relaxed);
    }
}

unsafe extern "system" fn raw_input_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_INPUT {
        if let Some(state) = HOOK_STATE.read().as_ref() {
            if state.remote_active.load(Ordering::SeqCst) {
                let mut size: u32 = 0;
                let hdr_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
                GetRawInputData(
                    lparam as HRAWINPUT,
                    RID_INPUT,
                    std::ptr::null_mut(),
                    &mut size,
                    hdr_size,
                );
                if size > 0 && size <= 1024 {
                    let mut buf = [0u8; 1024];
                    let copied = GetRawInputData(
                        lparam as HRAWINPUT,
                        RID_INPUT,
                        buf.as_mut_ptr() as *mut _,
                        &mut size,
                        hdr_size,
                    );
                    if copied != u32::MAX && copied >= hdr_size {
                        let raw = &*(buf.as_ptr() as *const RAWINPUT);
                        if raw.header.dwType == RIM_TYPEMOUSE {
                            let mouse = &raw.data.mouse;
                            let is_abs = (mouse.usFlags & MOUSE_MOVE_ABSOLUTE as u16) != 0;
                            let (dx, dy) = if is_abs {
                                let ax = mouse.lLastX;
                                let ay = mouse.lLastY;
                                if state.has_last_abs.swap(true, Ordering::Relaxed) {
                                    let px = state.last_abs_x.swap(ax, Ordering::Relaxed);
                                    let py = state.last_abs_y.swap(ay, Ordering::Relaxed);
                                    let vw = state.vw.load(Ordering::Relaxed).max(1);
                                    let vh = state.vh.load(Ordering::Relaxed).max(1);
                                    (((ax - px) * vw) / 65535, ((ay - py) * vh) / 65535)
                                } else {
                                    state.last_abs_x.store(ax, Ordering::Relaxed);
                                    state.last_abs_y.store(ay, Ordering::Relaxed);
                                    (0, 0)
                                }
                            } else {
                                (mouse.lLastX, mouse.lLastY)
                            };

                            if dx != 0 || dy != 0 {
                                (state.on_input)(CapturedInput::RawDelta { dx, dy });
                            }
                        }
                    }
                }
            } else {
                state.has_last_abs.store(false, Ordering::Relaxed);
                // Dual-source edge detection: WM_INPUT (RIDEV_INPUTSINK) + GetCursorPos is NOT
                // blocked by Windows UIPI or console/ConPTY quirks when WH_MOUSE_LL is skipped.
                let mut pt = POINT { x: 0, y: 0 };
                if GetCursorPos(&mut pt) != 0 {
                    let min_x = state.vx.load(Ordering::Relaxed);
                    let min_y = state.vy.load(Ordering::Relaxed);
                    let max_x = min_x + state.vw.load(Ordering::Relaxed) - 1;
                    let max_y = min_y + state.vh.load(Ordering::Relaxed) - 1;
                    if pt.x <= min_x + 1
                        || pt.x >= max_x - 1
                        || pt.y <= min_y + 1
                        || pt.y >= max_y - 1
                    {
                        (state.on_input)(CapturedInput::EdgeProbe { x: pt.x, y: pt.y });
                    }
                }
            }
        }
        // Per MSDN WM_INPUT contract, ALWAYS invoke DefWindowProcW so Windows cleans up
        // foreground (RIM_INPUT) raw-input buffers when TikusHub UI is visible/focused.
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn mouse_hook_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let info = &*(lparam as *const MSLLHOOKSTRUCT);
        if (info.flags & LLMHF_INJECTED) == 0 {
            let state_opt = HOOK_STATE.read().clone();
            if let Some(state) = state_opt {
                let remote = state.remote_active.load(Ordering::SeqCst);
                let msg = wparam as u32;

                match msg {
                    WM_MOUSEMOVE => {
                        if remote {
                            return 1;
                        } else {
                            let min_x = state.vx.load(Ordering::Relaxed);
                            let min_y = state.vy.load(Ordering::Relaxed);
                            let max_x = min_x + state.vw.load(Ordering::Relaxed) - 1;
                            let max_y = min_y + state.vh.load(Ordering::Relaxed) - 1;
                            let x = info.pt.x;
                            let y = info.pt.y;
                            if x <= min_x + 1 || x >= max_x - 1 || y <= min_y + 1 || y >= max_y - 1
                            {
                                (state.on_input)(CapturedInput::EdgeProbe { x, y });
                            }
                        }
                    }
                    WM_LBUTTONDOWN | WM_LBUTTONUP => {
                        if remote {
                            (state.on_input)(CapturedInput::MouseButton {
                                button: 1,
                                pressed: msg == WM_LBUTTONDOWN,
                            });
                            return 1;
                        }
                    }
                    WM_RBUTTONDOWN | WM_RBUTTONUP => {
                        if remote {
                            (state.on_input)(CapturedInput::MouseButton {
                                button: 2,
                                pressed: msg == WM_RBUTTONDOWN,
                            });
                            return 1;
                        }
                    }
                    WM_MBUTTONDOWN | WM_MBUTTONUP => {
                        if remote {
                            (state.on_input)(CapturedInput::MouseButton {
                                button: 3,
                                pressed: msg == WM_MBUTTONDOWN,
                            });
                            return 1;
                        }
                    }
                    WM_XBUTTONDOWN | WM_XBUTTONUP => {
                        if remote {
                            let xbtn = ((info.mouseData >> 16) & 0xFFFF) as u8;
                            let button = if xbtn == 1 { 4 } else { 5 };
                            (state.on_input)(CapturedInput::MouseButton {
                                button,
                                pressed: msg == WM_XBUTTONDOWN,
                            });
                            return 1;
                        }
                    }
                    WM_MOUSEWHEEL => {
                        if remote {
                            let delta = ((info.mouseData >> 16) as i16) as i32;
                            (state.on_input)(CapturedInput::MouseScroll { dx: 0, dy: delta });
                            return 1;
                        }
                    }
                    WM_MOUSEHWHEEL => {
                        if remote {
                            let delta = ((info.mouseData >> 16) as i16) as i32;
                            (state.on_input)(CapturedInput::MouseScroll { dx: delta, dy: 0 });
                            return 1;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

unsafe extern "system" fn keyboard_hook_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let info = &*(lparam as *const KBDLLHOOKSTRUCT);
        if (info.flags & LLKHF_INJECTED) == 0 {
            let state_opt = HOOK_STATE.read().clone();
            if let Some(state) = state_opt {
                let msg = wparam as u32;
                let pressed = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
                let vk = info.vkCode as u16;
                let vk_idx = (vk as usize) & 0xFF;
                let extended = (info.flags & LLKHF_EXTENDED) != 0;

                if vk == VK_CONTROL || vk == VK_LCONTROL || vk == VK_RCONTROL {
                    state.ctrl_down.store(pressed, Ordering::Relaxed);
                }
                if vk == VK_MENU || vk == VK_LMENU || vk == VK_RMENU {
                    state.alt_down.store(pressed, Ordering::Relaxed);
                }

                if pressed
                    && vk == VK_HOME
                    && state.ctrl_down.load(Ordering::Relaxed)
                    && state.alt_down.load(Ordering::Relaxed)
                {
                    (state.on_panic)();
                    return 1;
                }

                if pressed && vk == VK_SCROLL {
                    (state.on_toggle_lock)();
                }

                if state.remote_active.load(Ordering::SeqCst) {
                    if pressed {
                        state.remote_pressed_vks[vk_idx].store(true, Ordering::Relaxed);
                        let key = from_windows(vk, info.scanCode as u16, extended);
                        (state.on_input)(CapturedInput::Key { key, pressed: true });
                        return 1;
                    } else if state.remote_pressed_vks[vk_idx].swap(false, Ordering::Relaxed) {
                        let key = from_windows(vk, info.scanCode as u16, extended);
                        (state.on_input)(CapturedInput::Key { key, pressed: false });
                        return 1;
                    }
                    // Key was pressed BEFORE leaving Host — let key-up pass through to Host
                    // so Host modifiers/keys never stay stuck down.
                }
            }
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

pub fn wake_and_stop_thread(thread_id: u32) {
    if thread_id != 0 {
        unsafe {
            PostThreadMessageW(thread_id, WM_QUIT, 0, 0);
        }
    }
}

pub fn start_hook_thread(
    remote_active: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    on_input: Arc<dyn Fn(CapturedInput) + Send + Sync>,
    on_panic: Arc<dyn Fn() + Send + Sync>,
    on_toggle_lock: Arc<dyn Fn() + Send + Sync>,
) -> anyhow::Result<(Arc<AtomicU32>, Arc<AtomicU32>)> {
    let bounds = get_virtual_screen_bounds();
    let hook_thread_id = Arc::new(AtomicU32::new(0));
    let raw_thread_id = Arc::new(AtomicU32::new(0));
    let instance_id = NEXT_HOOK_INSTANCE_ID.fetch_add(1, Ordering::SeqCst);

    let state = Arc::new(HookState {
        instance_id,
        remote_active,
        on_input,
        on_panic,
        on_toggle_lock,
        ctrl_down: AtomicBool::new(false),
        alt_down: AtomicBool::new(false),
        remote_pressed_vks: std::array::from_fn(|_| AtomicBool::new(false)),
        vx: AtomicI32::new(bounds.x),
        vy: AtomicI32::new(bounds.y),
        vw: AtomicI32::new(bounds.width as i32),
        vh: AtomicI32::new(bounds.height as i32),
        last_abs_x: AtomicI32::new(0),
        last_abs_y: AtomicI32::new(0),
        has_last_abs: AtomicBool::new(false),
    });
    *HOOK_STATE.write() = Some(state);

    // Ensure focus sink exists up-front so ScreenEnter has zero thread-spawn delay.
    let _ = ensure_focus_sink();

    // Thread 1: Pure Win32 Low-Level Hooks (WH_MOUSE_LL + WH_KEYBOARD_LL) with its own
    // unobstructed message pump — never contends with high-frequency WM_INPUT mouse floods.
    let (hook_ready_tx, hook_ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    let hook_tid_clone = Arc::clone(&hook_thread_id);
    let hook_stop_flag = Arc::clone(&stop_flag);
    std::thread::Builder::new()
        .name("win32-ll-hooks".into())
        .spawn(move || unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            hook_tid_clone.store(GetCurrentThreadId(), Ordering::SeqCst);

            let hinst = GetModuleHandleW(std::ptr::null());
            let mouse_hook: HHOOK =
                SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), hinst, 0);
            let kbd_hook: HHOOK =
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), hinst, 0);

            if mouse_hook.is_null() || kbd_hook.is_null() {
                let err = GetLastError();
                if !mouse_hook.is_null() {
                    UnhookWindowsHookEx(mouse_hook);
                }
                if !kbd_hook.is_null() {
                    UnhookWindowsHookEx(kbd_hook);
                }
                let which = match (mouse_hook.is_null(), kbd_hook.is_null()) {
                    (true, true) => "mouse & keyboard",
                    (true, false) => "mouse",
                    (false, true) => "keyboard",
                    _ => "unknown",
                };
                let _ = hook_ready_tx.send(Err(format!(
                    "SetWindowsHookExW failed for {which} hook (Win32 error {err})"
                )));
                return;
            }
            let _ = hook_ready_tx.send(Ok(()));

            let mut msg: MSG = std::mem::zeroed();
            while !hook_stop_flag.load(Ordering::SeqCst) {
                let res = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
                if res <= 0 {
                    break;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            UnhookWindowsHookEx(mouse_hook);
            UnhookWindowsHookEx(kbd_hook);

            let mut guard = HOOK_STATE.write();
            if guard.as_ref().map(|s| s.instance_id) == Some(instance_id) {
                *guard = None;
            }
        })?;

    match hook_ready_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            stop_flag.store(true, Ordering::SeqCst);
            anyhow::bail!("{e}");
        }
        Err(_) => {
            stop_flag.store(true, Ordering::SeqCst);
            anyhow::bail!("Timed out waiting for Win32 low-level input hooks to initialize");
        }
    }

    // Thread 2: Dedicated Raw Input sink for hardware mouse deltas (isolated from LL hooks)
    // and removal of tao's unused foreground keyboard Raw Input registration.
    let raw_tid_clone = Arc::clone(&raw_thread_id);
    let raw_stop_flag = Arc::clone(&stop_flag);
    std::thread::Builder::new()
        .name("win32-raw-mouse".into())
        .spawn(move || unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            raw_tid_clone.store(GetCurrentThreadId(), Ordering::SeqCst);

            let class_name = to_wide("tikusHubRawInputSink");
            let hinst = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(raw_input_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                class_name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );

            if !hwnd.is_null() {
                let devices = [
                    RAWINPUTDEVICE {
                        usUsagePage: 0x01,
                        usUsage: 0x02, // Generic Mouse
                        dwFlags: RIDEV_INPUTSINK,
                        hwndTarget: hwnd,
                    },
                    RAWINPUTDEVICE {
                        usUsagePage: 0x01,
                        usUsage: 0x06, // Generic Keyboard (unregister tao's foreground hook)
                        dwFlags: RIDEV_REMOVE,
                        hwndTarget: std::ptr::null_mut(),
                    },
                ];
                RegisterRawInputDevices(
                    devices.as_ptr(),
                    devices.len() as u32,
                    std::mem::size_of::<RAWINPUTDEVICE>() as u32,
                );
            }

            let mut msg: MSG = std::mem::zeroed();
            while !raw_stop_flag.load(Ordering::SeqCst) {
                let res = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
                if res <= 0 {
                    break;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            if !hwnd.is_null() {
                let remove_mouse = RAWINPUTDEVICE {
                    usUsagePage: 0x01,
                    usUsage: 0x02,
                    dwFlags: RIDEV_REMOVE,
                    hwndTarget: std::ptr::null_mut(),
                };
                let _ = RegisterRawInputDevices(
                    &remove_mouse,
                    1,
                    std::mem::size_of::<RAWINPUTDEVICE>() as u32,
                );
                DestroyWindow(hwnd);
            }
        })?;

    Ok((hook_thread_id, raw_thread_id))
}

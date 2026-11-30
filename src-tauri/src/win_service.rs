//! Optional Windows Service (`--service`) + Console-Session `LocalSystem` Input Agent (`--input-agent`)
//! for controlling the Windows Login / Lock Screen (`Winlogon` secure desktop) and UAC prompts.
//!
//! Architecture (Windows Session 0 isolation compliant):
//! 1. `tikusHub.exe --service` runs as a Windows Service (`LocalSystem`, Session 0).
//!    It monitors `WTSGetActiveConsoleSessionId()` and launches `tikusHub.exe --input-agent`
//!    directly inside the active console session (`WinSta0`) by duplicating its `LocalSystem`
//!    token and re-targeting `TokenSessionId`.
//! 2. `tikusHub.exe --input-agent` runs headless as `LocalSystem` inside the active user's
//!    console session. Its dedicated injector thread dynamically attaches to whichever desktop
//!    is currently active (`Default` or `Winlogon`) via `OpenInputDesktop` + `SetThreadDesktop`,
//!    and serves a local-only Named Pipe (`\\.\pipe\TikusHubInputAgent`, `PIPE_REJECT_REMOTE_CLIENTS`).
//! 3. When the TikusHub Client GUI runs normally in the user's session, it transparently sends
//!    input-injection commands over the local pipe whenever the agent is available, falling back
//!    to direct local `SendInput` if the service is not installed.

use crate::keycodes::CanonicalKey;
use serde::Serialize;

pub const AGENT_FRAME_LEN: usize = 24;

#[derive(Debug, Clone, Serialize)]
pub struct ServiceStatusInfo {
    pub supported: bool,
    pub installed: bool,
    pub running: bool,
    pub agent_connected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AgentCommand {
    WakeAndMove { norm_x: f32, norm_y: f32 },
    MouseMoveNorm { norm_x: f32, norm_y: f32 },
    MouseButton { button: u8, pressed: bool },
    MouseScroll { dx: i32, dy: i32 },
    KeyEvent { key: CanonicalKey, pressed: bool },
    HideCursorCorner,
    Ping,
    /// Sent by the user-session GUI on startup/connect to take over from the pre-login standby client.
    GuiTakeover,
    /// Sent by the user-session GUI on explicit exit so standby stays off on the desktop until Winlogon.
    GuiStopped,
}

impl AgentCommand {
    pub fn encode(&self) -> [u8; AGENT_FRAME_LEN] {
        let mut buf = [0u8; AGENT_FRAME_LEN];
        match *self {
            AgentCommand::WakeAndMove { norm_x, norm_y } => {
                buf[0] = 1;
                buf[1..5].copy_from_slice(&norm_x.to_le_bytes());
                buf[5..9].copy_from_slice(&norm_y.to_le_bytes());
            }
            AgentCommand::MouseMoveNorm { norm_x, norm_y } => {
                buf[0] = 2;
                buf[1..5].copy_from_slice(&norm_x.to_le_bytes());
                buf[5..9].copy_from_slice(&norm_y.to_le_bytes());
            }
            AgentCommand::MouseButton { button, pressed } => {
                buf[0] = 3;
                buf[1] = button;
                buf[2] = u8::from(pressed);
            }
            AgentCommand::MouseScroll { dx, dy } => {
                buf[0] = 4;
                buf[1..5].copy_from_slice(&dx.to_le_bytes());
                buf[5..9].copy_from_slice(&dy.to_le_bytes());
            }
            AgentCommand::KeyEvent { key, pressed } => {
                buf[0] = 5;
                buf[1..3].copy_from_slice(&key.vk.to_le_bytes());
                buf[3..5].copy_from_slice(&key.scancode.to_le_bytes());
                buf[5..7].copy_from_slice(&key.evdev.to_le_bytes());
                buf[7] = u8::from(key.extended);
                buf[8] = u8::from(pressed);
            }
            AgentCommand::HideCursorCorner => {
                buf[0] = 6;
            }
            AgentCommand::Ping => {
                buf[0] = 7;
            }
            AgentCommand::GuiTakeover => {
                buf[0] = 8;
            }
            AgentCommand::GuiStopped => {
                buf[0] = 9;
            }
        }
        buf
    }

    pub fn decode(buf: &[u8; AGENT_FRAME_LEN]) -> Option<Self> {
        match buf[0] {
            1 => {
                let norm_x = f32::from_le_bytes(buf[1..5].try_into().ok()?);
                let norm_y = f32::from_le_bytes(buf[5..9].try_into().ok()?);
                Some(AgentCommand::WakeAndMove { norm_x, norm_y })
            }
            2 => {
                let norm_x = f32::from_le_bytes(buf[1..5].try_into().ok()?);
                let norm_y = f32::from_le_bytes(buf[5..9].try_into().ok()?);
                Some(AgentCommand::MouseMoveNorm { norm_x, norm_y })
            }
            3 => Some(AgentCommand::MouseButton {
                button: buf[1],
                pressed: buf[2] != 0,
            }),
            4 => {
                let dx = i32::from_le_bytes(buf[1..5].try_into().ok()?);
                let dy = i32::from_le_bytes(buf[5..9].try_into().ok()?);
                Some(AgentCommand::MouseScroll { dx, dy })
            }
            5 => {
                let vk = u16::from_le_bytes(buf[1..3].try_into().ok()?);
                let scancode = u16::from_le_bytes(buf[3..5].try_into().ok()?);
                let evdev = u16::from_le_bytes(buf[5..7].try_into().ok()?);
                let extended = buf[7] != 0;
                let pressed = buf[8] != 0;
                Some(AgentCommand::KeyEvent {
                    key: CanonicalKey {
                        vk,
                        scancode,
                        extended,
                        evdev,
                    },
                    pressed,
                })
            }
            6 => Some(AgentCommand::HideCursorCorner),
            7 => Some(AgentCommand::Ping),
            8 => Some(AgentCommand::GuiTakeover),
            9 => Some(AgentCommand::GuiStopped),
            _ => None,
        }
    }
}

#[cfg(target_os = "windows")]
mod win_impl {
    use super::{AgentCommand, ServiceStatusInfo, AGENT_FRAME_LEN};
    use crate::client::ClientEngine;
    use crate::clipboard::ClipboardBridgeState;
    use crate::config::{load_config, AppMode};
    use crate::file_bridge::FileBridgeState;
    use crate::keycodes::CanonicalKey;
    use parking_lot::Mutex;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE,
        HANDLE, INVALID_HANDLE_VALUE, NO_ERROR, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        DuplicateTokenEx, SecurityIdentification, SetTokenInformation, TokenPrimary,
        TokenSessionId, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_ALL_ACCESS,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
    };
    use windows_sys::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
        RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
        SC_MANAGER_CONNECT, SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_SHUTDOWN,
        SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE,
        SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_QUERY_STATUS, SERVICE_RUNNING,
        SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOPPED,
        SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    };
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop, HDESK,
        UOI_NAME,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThread,
        OpenProcess, SetThreadPriority, TerminateProcess, WaitForSingleObject,
        PROCESS_INFORMATION, PROCESS_SYNCHRONIZE, STARTUPINFOW, THREAD_PRIORITY_HIGHEST,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE,
        MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
        MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
        MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SetCursorPos, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
        SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE,
    };

    pub const SERVICE_NAME: &str = "TikusHubService";
    const SERVICE_DISPLAY_NAME: &str = "TikusHub Lock-Screen Input Service";
    const PIPE_NAME: &str = r"\\.\pipe\TikusHubInputAgent";
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
    const WTS_CONSOLE_CONNECT: u32 = 0x1;
    const WTS_SESSION_LOGOFF: u32 = 0x6;

    static SERVICE_STATUS_HANDLE_VAL: AtomicUsize = AtomicUsize::new(0);
    static SERVICE_STOP_FLAG: AtomicBool = AtomicBool::new(false);
    static SERVICE_RESPAWN_NEEDED: AtomicBool = AtomicBool::new(false);
    static IS_INPUT_AGENT: AtomicBool = AtomicBool::new(false);
    static LOCAL_INJECTOR_TX: Mutex<Option<mpsc::Sender<AgentCommand>>> = Mutex::new(None);

    pub fn is_input_agent_process() -> bool {
        IS_INPUT_AGENT.load(Ordering::Relaxed)
    }

    struct PipeClientState {
        handle: usize,
        last_attempt: Option<Instant>,
    }

    static PIPE_CLIENT: Mutex<PipeClientState> = Mutex::new(PipeClientState {
        handle: 0,
        last_attempt: None,
    });

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    // ==================== CLIENT-SIDE PIPE SENDER ====================

    fn try_connect_pipe(force: bool) -> Option<HANDLE> {
        let mut st = PIPE_CLIENT.lock();
        if st.handle != 0 {
            return Some(st.handle as HANDLE);
        }
        if !force {
            if let Some(t) = st.last_attempt {
                if t.elapsed() < Duration::from_millis(1500) {
                    return None;
                }
            }
        }
        st.last_attempt = Some(Instant::now());

        let name = to_wide(PIPE_NAME);
        let h = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if h != INVALID_HANDLE_VALUE && !h.is_null() {
            st.handle = h as usize;
            Some(h)
        } else {
            None
        }
    }

    fn reset_pipe_handle() {
        let mut st = PIPE_CLIENT.lock();
        if st.handle != 0 {
            unsafe {
                CloseHandle(st.handle as HANDLE);
            }
            st.handle = 0;
        }
    }

    /// Sends an input command to the privileged `LocalSystem` console-session input agent if running.
    /// Returns `true` if delivered to the agent; `false` if the service is unavailable (caller should
    /// fall back to direct local `SendInput`).
    pub fn try_send_agent_command(cmd: AgentCommand) -> bool {
        // Fast-path when running inside `--input-agent` itself (pre-login standby client):
        // deliver directly to our in-process Winlogon injector thread without touching the pipe!
        if let Some(ref tx) = *LOCAL_INJECTOR_TX.lock() {
            return tx.send(cmd).is_ok();
        }
        let frame = cmd.encode();
        let Some(h) = try_connect_pipe(false) else {
            return false;
        };
        let mut written: u32 = 0;
        let ok = unsafe {
            WriteFile(
                h,
                frame.as_ptr(),
                AGENT_FRAME_LEN as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok != 0 && written == AGENT_FRAME_LEN as u32 {
            true
        } else {
            reset_pipe_handle();
            false
        }
    }

    /// Notifies `--input-agent` that the user-session GUI is active so it immediately hands off
    /// and disconnects any pre-login standby client connection.
    pub fn notify_gui_takeover() -> bool {
        if is_input_agent_process() {
            return false;
        }
        let frame = AgentCommand::GuiTakeover.encode();
        let Some(h) = try_connect_pipe(true) else {
            return false;
        };
        let mut written: u32 = 0;
        let ok = unsafe {
            WriteFile(
                h,
                frame.as_ptr(),
                AGENT_FRAME_LEN as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok != 0 && written == AGENT_FRAME_LEN as u32 {
            true
        } else {
            reset_pipe_handle();
            false
        }
    }

    /// Notifies `--input-agent` that the user explicitly closed/quit the GUI, and closes the pipe.
    pub fn notify_gui_stopped() {
        if is_input_agent_process() {
            return;
        }
        if let Some(h) = try_connect_pipe(false) {
            let frame = AgentCommand::GuiStopped.encode();
            let mut written: u32 = 0;
            unsafe {
                WriteFile(
                    h,
                    frame.as_ptr(),
                    AGENT_FRAME_LEN as u32,
                    &mut written,
                    std::ptr::null_mut(),
                );
            }
        }
        reset_pipe_handle();
    }

    pub fn probe_agent_connected() -> bool {
        let frame = AgentCommand::Ping.encode();
        let Some(h) = try_connect_pipe(true) else {
            return false;
        };
        let mut written: u32 = 0;
        let ok = unsafe {
            WriteFile(
                h,
                frame.as_ptr(),
                AGENT_FRAME_LEN as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok != 0 && written == AGENT_FRAME_LEN as u32 {
            true
        } else {
            reset_pipe_handle();
            false
        }
    }

    // ==================== SERVICE MANAGEMENT (UI COMMANDS) ====================

    pub fn query_service_status() -> ServiceStatusInfo {
        let (installed, running) = unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if scm.is_null() {
                (false, false)
            } else {
                let svc_name = to_wide(SERVICE_NAME);
                let svc = OpenServiceW(scm, svc_name.as_ptr(), SERVICE_QUERY_STATUS);
                if svc.is_null() {
                    CloseServiceHandle(scm);
                    (false, false)
                } else {
                    let mut st: SERVICE_STATUS = std::mem::zeroed();
                    let ok = QueryServiceStatus(svc, &mut st);
                    CloseServiceHandle(svc);
                    CloseServiceHandle(scm);
                    (true, ok != 0 && st.dwCurrentState == SERVICE_RUNNING)
                }
            }
        };

        let agent_connected = if running {
            probe_agent_connected()
        } else {
            false
        };

        ServiceStatusInfo {
            supported: true,
            installed,
            running,
            agent_connected,
        }
    }

    pub fn install_service() -> Result<String, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe_str = exe.display().to_string();
        // `sc create` expects `binPath= "\"C:\path\tikusHub.exe\" --service"`
        let bin_arg = format!("\\\"{exe_str}\\\" --service");
        let sc_stop = format!("sc stop {SERVICE_NAME}");
        let sc_del = format!("sc delete {SERVICE_NAME}");
        let sc_create = format!(
            "sc create {SERVICE_NAME} binPath= \"{bin_arg}\" start= auto DisplayName= \"{SERVICE_DISPLAY_NAME}\""
        );
        let sc_desc = format!(
            "sc description {SERVICE_NAME} \"Allows TikusHub Client to auto-connect before Windows login (cold boot) and control cursor/keyboard on the Windows Lock Screen (Winlogon) and UAC prompts.\""
        );
        let sc_start = format!("sc start {SERVICE_NAME}");

        if crate::platform::is_running_as_admin() {
            let _ = Command::new("cmd")
                .raw_arg(format!("/C {sc_stop} >nul 2>&1 & timeout /t 1 /nobreak >nul & {sc_del} >nul 2>&1"))
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let out_c = Command::new("cmd")
                .raw_arg(format!("/C {sc_create}"))
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map_err(|e| format!("Failed to create service: {e}"))?;
            if !out_c.status.success() {
                let err = format!(
                    "{} {}",
                    String::from_utf8_lossy(&out_c.stdout),
                    String::from_utf8_lossy(&out_c.stderr)
                );
                return Err(format!("sc create failed: {}", err.trim()));
            }
            let _ = Command::new("cmd")
                .raw_arg(format!("/C {sc_desc}"))
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let out_s = Command::new("cmd")
                .raw_arg(format!("/C {sc_start}"))
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map_err(|e| format!("Failed to start service: {e}"))?;
            if out_s.status.success() {
                Ok("Installed and started TikusHub Lock-Screen Service (Winlogon Ready)".into())
            } else {
                let err = format!(
                    "{} {}",
                    String::from_utf8_lossy(&out_s.stdout),
                    String::from_utf8_lossy(&out_s.stderr)
                );
                Err(format!("Service created but failed to start: {}", err.trim()))
            }
        } else {
            let cmdline = format!(
                "/C {sc_stop} >nul 2>&1 & timeout /t 1 /nobreak >nul & {sc_del} >nul 2>&1 & {sc_create} & {sc_desc} & {sc_start}"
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
                Ok("UAC prompt launched to install & start TikusHub Lock-Screen Service".into())
            } else {
                Err("Administrator permission required (UAC cancelled or denied).".into())
            }
        }
    }

    pub fn uninstall_service() -> Result<String, String> {
        reset_pipe_handle();
        let sc_stop = format!("sc stop {SERVICE_NAME}");
        let sc_del = format!("sc delete {SERVICE_NAME}");

        if crate::platform::is_running_as_admin() {
            let _ = Command::new("cmd")
                .raw_arg(format!("/C {sc_stop} >nul 2>&1 & timeout /t 1 /nobreak >nul"))
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            let out = Command::new("cmd")
                .raw_arg(format!("/C {sc_del}"))
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map_err(|e| format!("Failed to delete service: {e}"))?;
            if out.status.success() {
                Ok("Stopped and removed TikusHub Lock-Screen Service".into())
            } else {
                let err = format!(
                    "{} {}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                Err(format!("sc delete failed: {}", err.trim()))
            }
        } else {
            let cmdline = format!(
                "/C {sc_stop} >nul 2>&1 & timeout /t 1 /nobreak >nul & {sc_del}"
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
                Ok("UAC prompt launched to remove TikusHub Lock-Screen Service".into())
            } else {
                Err("Administrator permission required (UAC cancelled or denied).".into())
            }
        }
    }

    // ==================== SESSION 0 WINDOWS SERVICE (`--service`) ====================

    fn report_service_status(state: u32, controls: u32, wait_hint: u32) {
        let h = SERVICE_STATUS_HANDLE_VAL.load(Ordering::SeqCst) as SERVICE_STATUS_HANDLE;
        if h.is_null() {
            return;
        }
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: controls,
            dwWin32ExitCode: NO_ERROR,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: wait_hint,
        };
        unsafe {
            SetServiceStatus(h, &status);
        }
    }

    unsafe extern "system" fn service_ctrl_handler(
        control: u32,
        event_type: u32,
        _event_data: *mut c_void,
        _context: *mut c_void,
    ) -> u32 {
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                SERVICE_STOP_FLAG.store(true, Ordering::SeqCst);
                report_service_status(SERVICE_STOP_PENDING, 0, 3000);
                NO_ERROR
            }
            SERVICE_CONTROL_SESSIONCHANGE => {
                // Only respawn `--input-agent` on console attach or user logoff; keep the existing
                // agent alive across LOCK / UNLOCK / LOGON in the same session so neither the
                // GUI pipe nor the pre-login standby handoff drops mid-transition.
                if event_type == WTS_CONSOLE_CONNECT || event_type == WTS_SESSION_LOGOFF {
                    SERVICE_RESPAWN_NEEDED.store(true, Ordering::SeqCst);
                }
                NO_ERROR
            }
            SERVICE_CONTROL_INTERROGATE => NO_ERROR,
            _ => NO_ERROR,
        }
    }

    /// Spawns `tikusHub.exe --input-agent --parent-pid <pid>` as `LocalSystem` inside
    /// the given interactive console session (`WinSta0`).
    fn spawn_input_agent_in_session(session_id: u32) -> Option<HANDLE> {
        let exe = std::env::current_exe().ok()?;
        let self_pid = unsafe { GetCurrentProcessId() };
        let cmdline = format!("\"{}\" --input-agent --parent-pid {self_pid}", exe.display());
        let mut cmdline_w = to_wide(&cmdline);
        let mut desktop_w = to_wide("winsta0\\default");

        unsafe {
            let mut my_token: HANDLE = std::ptr::null_mut();
            if windows_sys::Win32::System::Threading::OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ALL_ACCESS,
                &mut my_token,
            ) == 0
            {
                return None;
            }

            let mut dup_token: HANDLE = std::ptr::null_mut();
            let dup_ok = DuplicateTokenEx(
                my_token,
                MAXIMUM_ALLOWED,
                std::ptr::null(),
                SecurityIdentification,
                TokenPrimary,
                &mut dup_token,
            );
            CloseHandle(my_token);
            if dup_ok == 0 || dup_token.is_null() {
                return None;
            }

            let mut sid = session_id;
            let set_ok = SetTokenInformation(
                dup_token,
                TokenSessionId,
                &mut sid as *mut u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
            if set_ok == 0 {
                CloseHandle(dup_token);
                return None;
            }

            let mut si: STARTUPINFOW = std::mem::zeroed();
            si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
            si.lpDesktop = desktop_w.as_mut_ptr();
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();

            let ok = CreateProcessAsUserW(
                dup_token,
                std::ptr::null(),
                cmdline_w.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_NO_WINDOW,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            );
            CloseHandle(dup_token);

            if ok != 0 {
                if !pi.hThread.is_null() {
                    CloseHandle(pi.hThread);
                }
                Some(pi.hProcess)
            } else {
                None
            }
        }
    }

    fn is_process_alive(h: HANDLE) -> bool {
        if h.is_null() {
            return false;
        }
        unsafe { WaitForSingleObject(h, 0) != WAIT_OBJECT_0 }
    }

    fn terminate_and_close(h: &mut Option<HANDLE>) {
        if let Some(proc_h) = h.take() {
            unsafe {
                TerminateProcess(proc_h, 0);
                WaitForSingleObject(proc_h, 1500);
                CloseHandle(proc_h);
            }
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
        let name = to_wide(SERVICE_NAME);
        let h = RegisterServiceCtrlHandlerExW(
            name.as_ptr(),
            Some(service_ctrl_handler),
            std::ptr::null(),
        );
        if h.is_null() {
            return;
        }
        SERVICE_STATUS_HANDLE_VAL.store(h as usize, Ordering::SeqCst);
        report_service_status(SERVICE_START_PENDING, 0, 3000);
        report_service_status(
            SERVICE_RUNNING,
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE,
            0,
        );

        let mut agent_proc: Option<HANDLE> = None;
        let mut agent_session: u32 = 0xFFFF_FFFF;

        while !SERVICE_STOP_FLAG.load(Ordering::SeqCst) {
            let active_sid = WTSGetActiveConsoleSessionId();
            let respawn_needed = SERVICE_RESPAWN_NEEDED.swap(false, Ordering::SeqCst);

            if active_sid == 0xFFFF_FFFF {
                terminate_and_close(&mut agent_proc);
                agent_session = 0xFFFF_FFFF;
            } else {
                let alive = agent_proc.map(is_process_alive).unwrap_or(false);
                if !alive || respawn_needed || active_sid != agent_session {
                    terminate_and_close(&mut agent_proc);
                    agent_proc = spawn_input_agent_in_session(active_sid);
                    agent_session = if agent_proc.is_some() {
                        active_sid
                    } else {
                        0xFFFF_FFFF
                    };
                }
            }

            std::thread::sleep(Duration::from_millis(500));
        }

        terminate_and_close(&mut agent_proc);
        report_service_status(SERVICE_STOPPED, 0, 0);
    }

    pub fn run_windows_service() {
        let mut name = to_wide(SERVICE_NAME);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: name.as_mut_ptr(),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: std::ptr::null_mut(),
                lpServiceProc: None,
            },
        ];
        unsafe {
            StartServiceCtrlDispatcherW(table.as_ptr());
        }
    }

    // ==================== CONSOLE-SESSION `LocalSystem` INPUT AGENT (`--input-agent`) ====================

    struct DesktopAttacher {
        current_desk: HDESK,
        current_name: Vec<u16>,
        last_check: Instant,
    }

    impl DesktopAttacher {
        fn new() -> Self {
            Self {
                current_desk: std::ptr::null_mut(),
                current_name: Vec::new(),
                last_check: Instant::now() - Duration::from_secs(10),
            }
        }

        fn desktop_name(desk: HDESK) -> Vec<u16> {
            let mut buf = [0u16; 128];
            let mut needed: u32 = 0;
            let ok = unsafe {
                GetUserObjectInformationW(
                    desk as HANDLE,
                    UOI_NAME,
                    buf.as_mut_ptr() as *mut c_void,
                    (buf.len() * 2) as u32,
                    &mut needed,
                )
            };
            if ok != 0 {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                buf[..len].to_vec()
            } else {
                Vec::new()
            }
        }

        /// Dynamically attaches the calling injector thread to whichever desktop currently
        /// receives input (`Default`, `Winlogon` lock screen, or UAC secure desktop).
        fn ensure_synced(&mut self, force: bool) {
            if !force && self.last_check.elapsed() < Duration::from_millis(120) {
                return;
            }
            self.last_check = Instant::now();

            let desk = unsafe { OpenInputDesktop(0, 0, MAXIMUM_ALLOWED) };
            if desk.is_null() {
                return;
            }
            let name = Self::desktop_name(desk);
            if !force && !self.current_desk.is_null() && !name.is_empty() && name == self.current_name {
                unsafe {
                    CloseDesktop(desk);
                }
                return;
            }

            let switched = unsafe { SetThreadDesktop(desk) } != 0;
            if switched {
                if !self.current_desk.is_null() {
                    unsafe {
                        CloseDesktop(self.current_desk);
                    }
                }
                self.current_desk = desk;
                self.current_name = name;
            } else {
                unsafe {
                    CloseDesktop(desk);
                }
            }
        }
    }

    impl Drop for DesktopAttacher {
        fn drop(&mut self) {
            if !self.current_desk.is_null() {
                unsafe {
                    CloseDesktop(self.current_desk);
                }
            }
        }
    }

    fn exec_send_input(attacher: &mut DesktopAttacher, input: &INPUT) {
        let sent = unsafe { SendInput(1, input, std::mem::size_of::<INPUT>() as i32) };
        if sent == 0 {
            // Desktop likely just transitioned (e.g., Win+L -> Winlogon or UAC popup);
            // immediately re-attach to the active input desktop and retry once!
            attacher.ensure_synced(true);
            unsafe {
                SendInput(1, input, std::mem::size_of::<INPUT>() as i32);
            }
        }
    }

    fn exec_agent_command(attacher: &mut DesktopAttacher, cmd: AgentCommand) {
        attacher.ensure_synced(false);

        match cmd {
            AgentCommand::WakeAndMove { norm_x, norm_y } => {
                attacher.ensure_synced(true);
                unsafe {
                    SetThreadExecutionState(ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
                }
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
                exec_send_input(attacher, &nudge);
                let abs_x = (norm_x.clamp(0.0, 1.0) * 65535.0).round() as i32;
                let abs_y = (norm_y.clamp(0.0, 1.0) * 65535.0).round() as i32;
                let mov = INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: abs_x,
                            dy: abs_y,
                            mouseData: 0,
                            dwFlags: MOUSEEVENTF_MOVE
                                | MOUSEEVENTF_ABSOLUTE
                                | MOUSEEVENTF_VIRTUALDESK,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                exec_send_input(attacher, &mov);
            }
            AgentCommand::MouseMoveNorm { norm_x, norm_y } => {
                let abs_x = (norm_x.clamp(0.0, 1.0) * 65535.0).round() as i32;
                let abs_y = (norm_y.clamp(0.0, 1.0) * 65535.0).round() as i32;
                let mov = INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: abs_x,
                            dy: abs_y,
                            mouseData: 0,
                            dwFlags: MOUSEEVENTF_MOVE
                                | MOUSEEVENTF_ABSOLUTE
                                | MOUSEEVENTF_VIRTUALDESK,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                exec_send_input(attacher, &mov);
            }
            AgentCommand::MouseButton { button, pressed } => {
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
                exec_send_input(attacher, &input);
            }
            AgentCommand::MouseScroll { dx, dy } => {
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
                    exec_send_input(attacher, &input);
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
                    exec_send_input(attacher, &input);
                }
            }
            AgentCommand::KeyEvent { key, pressed } => {
                inject_key_on_desktop(attacher, key, pressed);
            }
            AgentCommand::HideCursorCorner => unsafe {
                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
                let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
                let (max_x, max_y) = if vw > 0 && vh > 0 {
                    (vx + vw - 1, vy + vh - 1)
                } else {
                    (
                        GetSystemMetrics(SM_CXSCREEN).max(640) - 1,
                        GetSystemMetrics(SM_CYSCREEN).max(480) - 1,
                    )
                };
                if SetCursorPos(max_x, max_y) == 0 {
                    attacher.ensure_synced(true);
                    SetCursorPos(max_x, max_y);
                }
            },
            AgentCommand::Ping | AgentCommand::GuiTakeover | AgentCommand::GuiStopped => {}
        }
    }

    fn inject_key_on_desktop(attacher: &mut DesktopAttacher, key: CanonicalKey, pressed: bool) {
        if key.vk == 0 && key.scancode == 0 {
            return;
        }
        let mut flags = 0u32;
        if !pressed {
            flags |= KEYEVENTF_KEYUP;
        }
        if key.extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        let scan = if key.scancode != 0 {
            key.scancode
        } else {
            unsafe { MapVirtualKeyW(key.vk as u32, MAPVK_VK_TO_VSC) as u16 }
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
        exec_send_input(attacher, &input);
    }

    /// Checks whether the currently active input desktop in this console session is `Winlogon`
    /// (cold-boot login screen, lock screen, or UAC secure desktop) without altering thread desktop.
    fn is_current_desktop_winlogon() -> bool {
        let desk = unsafe { OpenInputDesktop(0, 0, MAXIMUM_ALLOWED) };
        if desk.is_null() {
            return false;
        }
        let name_u16 = DesktopAttacher::desktop_name(desk);
        unsafe {
            CloseDesktop(desk);
        }
        let name = String::from_utf16_lossy(&name_u16);
        name.eq_ignore_ascii_case("Winlogon")
    }

    struct StandbyControl {
        gui_connected: AtomicBool,
        gui_explicit_quit: AtomicBool,
        notify: tokio::sync::Notify,
    }

    impl StandbyControl {
        fn new() -> Self {
            Self {
                gui_connected: AtomicBool::new(false),
                gui_explicit_quit: AtomicBool::new(false),
                notify: tokio::sync::Notify::new(),
            }
        }
    }

    /// Runs a headless pre-login Client inside `--input-agent` on cold boot / Winlogon so the
    /// Host can control the Client login screen before any user logs in. Yields cleanly the instant
    /// the user-session GUI starts and sends `GuiTakeover` over the Named Pipe.
    fn spawn_prelogin_standby_supervisor(ctrl: Arc<StandbyControl>) {
        let _ = std::thread::Builder::new()
            .name("prelogin-standby".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                rt.block_on(async move {
                    // Brief initial grace window so an already-running GUI (e.g., right after
                    // "Install Service") can connect and send `GuiTakeover` first.
                    let _ = tokio::time::timeout(
                        Duration::from_millis(1500),
                        ctrl.notify.notified(),
                    )
                    .await;

                    let standby_client = Arc::new(ClientEngine::new());
                    let file_bridge = Arc::new(FileBridgeState::new());
                    let clip_bridge = Arc::new(ClipboardBridgeState::new());
                    let mut standby_running = false;
                    let mut standby_was_active = false;

                    loop {
                        let gui_active = ctrl.gui_connected.load(Ordering::SeqCst);
                        let is_winlogon = is_current_desktop_winlogon();
                        if is_winlogon {
                            // Machine is back on Winlogon (cold boot, logoff, or lock screen).
                            ctrl.gui_explicit_quit.store(false, Ordering::SeqCst);
                        }
                        let explicit_quit = ctrl.gui_explicit_quit.load(Ordering::SeqCst);

                        if gui_active || explicit_quit {
                            if standby_running {
                                standby_client.disconnect().await;
                                standby_running = false;
                            }
                            standby_was_active = false;
                        } else {
                            let cfg = load_config();
                            let valid_client_cfg = cfg.mode == AppMode::Client
                                && !cfg.client.server_ip.trim().is_empty()
                                && cfg.client.port > 0;
                            // Activate on cold-boot/Winlogon login screen, stay connected across
                            // the Winlogon -> Default login transition until the GUI takes over,
                            // or if Startup Tray is enabled and no GUI is attached yet.
                            let should_run = valid_client_cfg
                                && (is_winlogon || standby_was_active || cfg.auto_start_in_tray);

                            if should_run && !standby_running {
                                let mut ccfg = cfg.client.clone();
                                ccfg.auto_reconnect = true;
                                ccfg.clipboard_sync = false;
                                ccfg.auto_accept_files = false;
                                if standby_client
                                    .connect(
                                        ccfg,
                                        Arc::clone(&file_bridge),
                                        Arc::clone(&clip_bridge),
                                    )
                                    .await
                                    .is_ok()
                                {
                                    standby_running = true;
                                    standby_was_active = true;
                                }
                            } else if !should_run && standby_running {
                                standby_client.disconnect().await;
                                standby_running = false;
                                standby_was_active = false;
                            } else if standby_running {
                                // Guard against standby client exiting on its own.
                                let st = standby_client.status();
                                if !st.connected && !st.connecting {
                                    standby_running = false;
                                }
                            }
                        }

                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            ctrl.notify.notified(),
                        )
                        .await;
                    }
                });
            });
    }

    pub fn run_input_agent(parent_pid: Option<u32>) {
        IS_INPUT_AGENT.store(true, Ordering::SeqCst);

        // Watchdog: exit cleanly if parent `--service` exits unexpectedly.
        if let Some(ppid) = parent_pid {
            let _ = std::thread::Builder::new()
                .name("agent-parent-watch".into())
                .spawn(move || unsafe {
                    let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, ppid);
                    if !h.is_null() {
                        WaitForSingleObject(h, u32::MAX);
                        CloseHandle(h);
                        std::process::exit(0);
                    }
                });
        }

        // Dedicated desktop-switching injector thread (MUST own zero windows or hooks so
        // `SetThreadDesktop` always succeeds across Default <-> Winlogon transitions).
        let (tx, rx) = mpsc::channel::<AgentCommand>();
        *LOCAL_INJECTOR_TX.lock() = Some(tx.clone());
        let _ = std::thread::Builder::new()
            .name("winlogon-injector".into())
            .spawn(move || {
                unsafe {
                    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
                }
                let mut attacher = DesktopAttacher::new();
                attacher.ensure_synced(true);
                while let Ok(cmd) = rx.recv() {
                    exec_agent_command(&mut attacher, cmd);
                }
            });

        // Start headless pre-login standby client supervisor (cold-boot Winlogon auto-connect).
        let standby_ctrl = Arc::new(StandbyControl::new());
        spawn_prelogin_standby_supervisor(Arc::clone(&standby_ctrl));

        // Create local-only Named Pipe allowing Authenticated Users (Client GUI) + SYSTEM.
        let sddl = to_wide("D:(A;;GRGW;;;AU)(A;;GA;;;SY)");
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let sd_ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        if sd_ok == 0 || sd.is_null() {
            return;
        }

        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let pipe_name = to_wide(PIPE_NAME);

        let pipe = unsafe {
            CreateNamedPipeW(
                pipe_name.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                4,
                4096,
                65536,
                0,
                &sa,
            )
        };
        unsafe {
            LocalFree(sd);
        }
        if pipe == INVALID_HANDLE_VALUE || pipe.is_null() {
            return;
        }

        loop {
            let connected = unsafe {
                let ok = ConnectNamedPipe(pipe, std::ptr::null_mut());
                ok != 0 || GetLastError() == ERROR_PIPE_CONNECTED
            };
            if connected {
                let mut frame = [0u8; AGENT_FRAME_LEN];
                loop {
                    let mut filled = 0usize;
                    let mut eof = false;
                    while filled < AGENT_FRAME_LEN {
                        let mut read_bytes: u32 = 0;
                        let ok = unsafe {
                            ReadFile(
                                pipe,
                                frame[filled..].as_mut_ptr(),
                                (AGENT_FRAME_LEN - filled) as u32,
                                &mut read_bytes,
                                std::ptr::null_mut(),
                            )
                        };
                        if ok == 0 || read_bytes == 0 {
                            eof = true;
                            break;
                        }
                        filled += read_bytes as usize;
                    }
                    if eof {
                        break;
                    }
                    if let Some(cmd) = AgentCommand::decode(&frame) {
                        match cmd {
                            AgentCommand::GuiTakeover => {
                                standby_ctrl.gui_explicit_quit.store(false, Ordering::SeqCst);
                                standby_ctrl.gui_connected.store(true, Ordering::SeqCst);
                                standby_ctrl.notify.notify_one();
                            }
                            AgentCommand::GuiStopped => {
                                standby_ctrl.gui_explicit_quit.store(true, Ordering::SeqCst);
                                standby_ctrl.gui_connected.store(false, Ordering::SeqCst);
                                standby_ctrl.notify.notify_one();
                            }
                            AgentCommand::Ping => {}
                            other => {
                                // Any active input command from GUI also confirms GUI owns the link.
                                if !standby_ctrl.gui_connected.swap(true, Ordering::SeqCst) {
                                    standby_ctrl.notify.notify_one();
                                }
                                if tx.send(other).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
                standby_ctrl.gui_connected.store(false, Ordering::SeqCst);
                standby_ctrl.notify.notify_one();
                unsafe {
                    DisconnectNamedPipe(pipe);
                }
            } else {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub use win_impl::{
    install_service, is_input_agent_process, notify_gui_stopped, notify_gui_takeover,
    query_service_status, run_input_agent, run_windows_service, try_send_agent_command,
    uninstall_service,
};

#[cfg(not(target_os = "windows"))]
pub fn is_input_agent_process() -> bool {
    false
}

#[cfg(not(target_os = "windows"))]
pub fn notify_gui_takeover() -> bool {
    false
}

#[cfg(not(target_os = "windows"))]
pub fn notify_gui_stopped() {}

#[cfg(not(target_os = "windows"))]
pub fn try_send_agent_command(_cmd: AgentCommand) -> bool {
    false
}

#[cfg(not(target_os = "windows"))]
pub fn query_service_status() -> ServiceStatusInfo {
    ServiceStatusInfo {
        supported: false,
        installed: false,
        running: false,
        agent_connected: false,
    }
}

#[cfg(not(target_os = "windows"))]
pub fn install_service() -> Result<String, String> {
    Err("Windows Lock-Screen Service is Windows-only.".into())
}

#[cfg(not(target_os = "windows"))]
pub fn uninstall_service() -> Result<String, String> {
    Err("Windows Lock-Screen Service is Windows-only.".into())
}

#[cfg(not(target_os = "windows"))]
pub fn run_windows_service() {}

#[cfg(not(target_os = "windows"))]
pub fn run_input_agent(_parent_pid: Option<u32>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keycodes::from_windows;

    #[test]
    fn agent_command_frame_roundtrip() {
        let cases = [
            AgentCommand::WakeAndMove {
                norm_x: 0.25,
                norm_y: 0.75,
            },
            AgentCommand::MouseMoveNorm {
                norm_x: 0.5,
                norm_y: 0.1,
            },
            AgentCommand::MouseButton {
                button: 2,
                pressed: true,
            },
            AgentCommand::MouseScroll { dx: -120, dy: 240 },
            AgentCommand::KeyEvent {
                key: from_windows(0x41, 0x1E, false),
                pressed: true,
            },
            AgentCommand::HideCursorCorner,
            AgentCommand::Ping,
            AgentCommand::GuiTakeover,
            AgentCommand::GuiStopped,
        ];
        for c in cases {
            let encoded = c.encode();
            let decoded = AgentCommand::decode(&encoded).expect("valid frame");
            assert_eq!(decoded, c);
        }
    }
}

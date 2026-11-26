use super::{CapturedInput, ScreenBounds};
use crate::keycodes::{from_linux_x11, to_linux_x11, CanonicalKey};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{self, ConnectionExt, GrabMode, ModMask, ScreenSaver};
use x11rb::protocol::xtest::ConnectionExt as XTestExt;

pub fn pulse_keep_awake() {
    if let Ok((conn, _)) = x11rb::connect(None) {
        let _ = conn.force_screen_saver(ScreenSaver::RESET);
        let _ = conn.flush();
    }
}

pub fn pick_file_dialog(title: &str) -> Option<std::path::PathBuf> {
    if let Ok(out) = std::process::Command::new("zenity")
        .args(["--file-selection", "--title", title])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return Some(std::path::PathBuf::from(s));
            }
        }
    }
    None
}

pub fn run_keep_awake_loop(stop_flag: Arc<AtomicBool>) {
    let mut ticks = 0u32;
    while !stop_flag.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(500));
        ticks += 1;
        if ticks >= 50 {
            ticks = 0;
            pulse_keep_awake();
        }
    }
}

pub fn get_virtual_screen_bounds() -> ScreenBounds {
    if let Ok((conn, screen_num)) = x11rb::connect(None) {
        let screen = &conn.setup().roots[screen_num];
        return ScreenBounds {
            x: 0,
            y: 0,
            width: screen.width_in_pixels as u32,
            height: screen.height_in_pixels as u32,
        };
    }
    ScreenBounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    }
}

pub fn move_cursor_abs(x: i32, y: i32) {
    if let Ok((conn, screen_num)) = x11rb::connect(None) {
        let root = conn.setup().roots[screen_num].root;
        let _ = conn.warp_pointer(x11rb::NONE, root, 0, 0, 0, 0, x as i16, y as i16);
        let _ = conn.flush();
    }
}

pub fn inject_mouse_move_norm(norm_x: f32, norm_y: f32, _dx: i32, _dy: i32) {
    if let Ok((conn, screen_num)) = x11rb::connect(None) {
        let screen = &conn.setup().roots[screen_num];
        let root = screen.root;
        let nx = (norm_x.clamp(0.0, 1.0) * (screen.width_in_pixels.saturating_sub(1)) as f32)
            .round() as i16;
        let ny = (norm_y.clamp(0.0, 1.0) * (screen.height_in_pixels.saturating_sub(1)) as f32)
            .round() as i16;
        let _ = conn.xtest_fake_input(xproto::MOTION_NOTIFY_EVENT, 0, 0, root, nx, ny, 0);
        let _ = conn.flush();
    }
}

pub fn inject_mouse_button(button: u8, pressed: bool) {
    if let Ok((conn, screen_num)) = x11rb::connect(None) {
        let root = conn.setup().roots[screen_num].root;
        let xbtn = match button {
            1 => 1,
            2 => 3,
            3 => 2,
            4 => 8,
            5 => 9,
            _ => return,
        };
        let event_type = if pressed {
            xproto::BUTTON_PRESS_EVENT
        } else {
            xproto::BUTTON_RELEASE_EVENT
        };
        let _ = conn.xtest_fake_input(event_type, xbtn, 0, root, 0, 0, 0);
        let _ = conn.flush();
    }
}

pub fn inject_mouse_scroll(dx: i32, dy: i32) {
    if let Ok((conn, screen_num)) = x11rb::connect(None) {
        let root = conn.setup().roots[screen_num].root;
        if dy != 0 {
            let btn = if dy > 0 { 4 } else { 5 };
            let _ = conn.xtest_fake_input(xproto::BUTTON_PRESS_EVENT, btn, 0, root, 0, 0, 0);
            let _ = conn.xtest_fake_input(xproto::BUTTON_RELEASE_EVENT, btn, 0, root, 0, 0, 0);
        }
        if dx != 0 {
            let btn = if dx > 0 { 7 } else { 6 };
            let _ = conn.xtest_fake_input(xproto::BUTTON_PRESS_EVENT, btn, 0, root, 0, 0, 0);
            let _ = conn.xtest_fake_input(xproto::BUTTON_RELEASE_EVENT, btn, 0, root, 0, 0, 0);
        }
        let _ = conn.flush();
    }
}

pub fn inject_key(key: CanonicalKey, pressed: bool) -> bool {
    let Some(x_keycode) = to_linux_x11(key) else {
        return true;
    };
    if let Ok((conn, screen_num)) = x11rb::connect(None) {
        let root = conn.setup().roots[screen_num].root;
        let event_type = if pressed {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        let _ = conn.xtest_fake_input(event_type, x_keycode, 0, root, 0, 0, 0);
        let _ = conn.flush();
        return true;
    }
    false
}

pub fn start_capture_thread(
    remote_active: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    on_input: Arc<dyn Fn(CapturedInput) + Send + Sync>,
    on_panic: Arc<dyn Fn() + Send + Sync>,
    on_toggle_lock: Arc<dyn Fn() + Send + Sync>,
) -> anyhow::Result<()> {
    std::thread::Builder::new()
        .name("linux-x11-capture".into())
        .spawn(move || {
            let Ok((conn, screen_num)) = x11rb::connect(None) else {
                tracing::error!("Failed to connect to X11 display for input capture");
                return;
            };
            let screen = &conn.setup().roots[screen_num];
            let root = screen.root;
            let park_x = (screen.width_in_pixels / 2) as i16;
            let park_y = (screen.height_in_pixels / 2) as i16;
            let mut grabbed = false;

            while !stop_flag.load(Ordering::SeqCst) {
                let want_grab = remote_active.load(Ordering::SeqCst);
                if want_grab && !grabbed {
                    let mask = xproto::EventMask::POINTER_MOTION
                        | xproto::EventMask::BUTTON_PRESS
                        | xproto::EventMask::BUTTON_RELEASE;
                    let _ = conn.grab_pointer(
                        true,
                        root,
                        mask,
                        GrabMode::ASYNC,
                        GrabMode::ASYNC,
                        root,
                        x11rb::NONE,
                        x11rb::CURRENT_TIME,
                    );
                    let _ = conn.grab_keyboard(
                        true,
                        root,
                        x11rb::CURRENT_TIME,
                        GrabMode::ASYNC,
                        GrabMode::ASYNC,
                    );
                    let _ = conn.warp_pointer(x11rb::NONE, root, 0, 0, 0, 0, park_x, park_y);
                    let _ = conn.flush();
                    grabbed = true;
                } else if !want_grab && grabbed {
                    let _ = conn.ungrab_pointer(x11rb::CURRENT_TIME);
                    let _ = conn.ungrab_keyboard(x11rb::CURRENT_TIME);
                    let _ = conn.flush();
                    grabbed = false;
                }

                if grabbed {
                    while let Ok(Some(ev)) = conn.poll_for_event() {
                        match ev {
                            x11rb::protocol::Event::MotionNotify(m) => {
                                let dx = m.root_x as i32 - park_x as i32;
                                let dy = m.root_y as i32 - park_y as i32;
                                if dx != 0 || dy != 0 {
                                    on_input(CapturedInput::RawDelta { dx, dy });
                                    let _ = conn.warp_pointer(
                                        x11rb::NONE,
                                        root,
                                        0,
                                        0,
                                        0,
                                        0,
                                        park_x,
                                        park_y,
                                    );
                                    let _ = conn.flush();
                                }
                            }
                            x11rb::protocol::Event::ButtonPress(b) => {
                                handle_x_button(b.detail, true, &on_input);
                            }
                            x11rb::protocol::Event::ButtonRelease(b) => {
                                handle_x_button(b.detail, false, &on_input);
                            }
                            x11rb::protocol::Event::KeyPress(k) => {
                                let mods = k.state;
                                if k.detail == 110
                                    && mods.contains(ModMask::CONTROL)
                                    && mods.contains(ModMask::M1)
                                {
                                    on_panic();
                                } else if k.detail == 78 {
                                    on_toggle_lock();
                                } else {
                                    on_input(CapturedInput::Key {
                                        key: from_linux_x11(k.detail),
                                        pressed: true,
                                    });
                                }
                            }
                            x11rb::protocol::Event::KeyRelease(k) => {
                                on_input(CapturedInput::Key {
                                    key: from_linux_x11(k.detail),
                                    pressed: false,
                                });
                            }
                            _ => {}
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                } else {
                    if let Ok(reply) = conn.query_pointer(root).and_then(|c| c.reply()) {
                        on_input(CapturedInput::EdgeProbe {
                            x: reply.root_x as i32,
                            y: reply.root_y as i32,
                        });
                    }
                    std::thread::sleep(std::time::Duration::from_millis(6));
                }
            }

            if grabbed {
                let _ = conn.ungrab_pointer(x11rb::CURRENT_TIME);
                let _ = conn.ungrab_keyboard(x11rb::CURRENT_TIME);
                let _ = conn.flush();
            }
        })?;

    Ok(())
}

fn handle_x_button(
    detail: u8,
    pressed: bool,
    on_input: &Arc<dyn Fn(CapturedInput) + Send + Sync>,
) {
    match detail {
        1 => on_input(CapturedInput::MouseButton { button: 1, pressed }),
        2 => on_input(CapturedInput::MouseButton { button: 3, pressed }),
        3 => on_input(CapturedInput::MouseButton { button: 2, pressed }),
        4 if pressed => on_input(CapturedInput::MouseScroll { dx: 0, dy: 120 }),
        5 if pressed => on_input(CapturedInput::MouseScroll { dx: 0, dy: -120 }),
        6 if pressed => on_input(CapturedInput::MouseScroll { dx: -120, dy: 0 }),
        7 if pressed => on_input(CapturedInput::MouseScroll { dx: 120, dy: 0 }),
        8 => on_input(CapturedInput::MouseButton { button: 4, pressed }),
        9 => on_input(CapturedInput::MouseButton { button: 5, pressed }),
        _ => {}
    }
}

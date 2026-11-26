/// Cross-platform keycode translation between Win32 VK+Extended and Linux evdev/X11 keycodes.
///
/// Linux X11 keycode = evdev_keycode + 8.
/// On Windows <-> Windows, the original `vk`, `scancode`, and `extended` fields are passed directly
/// for 100% native fidelity (including AltGr, Right Ctrl/Alt, Win key, Media keys, and games).
/// On Windows <-> Linux, we translate via this table.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CanonicalKey {
    /// Win32 Virtual-Key code (0 if unknown)
    pub vk: u16,
    /// Hardware scancode (Win32 Set 1 make code on Windows, evdev code on Linux)
    pub scancode: u16,
    /// Extended key flag (arrows, nav cluster, right ctrl/alt, super, numpad enter/div)
    pub extended: bool,
    /// Linux evdev keycode (0 if unmapped)
    pub evdev: u16,
}

/// Mapping table: (win32_vk, extended, linux_evdev)
const KEY_MAP: &[(u16, bool, u16)] = &[
    // Escape & Function keys
    (0x1B, false, 1),   // ESC
    (0x70, false, 59),  // F1
    (0x71, false, 60),  // F2
    (0x72, false, 61),  // F3
    (0x73, false, 62),  // F4
    (0x74, false, 63),  // F5
    (0x75, false, 64),  // F6
    (0x76, false, 65),  // F7
    (0x77, false, 66),  // F8
    (0x78, false, 67),  // F9
    (0x79, false, 68),  // F10
    (0x7A, false, 87),  // F11
    (0x7B, false, 88),  // F12
    // Number row
    (0xC0, false, 41),  // ` ~
    (0x31, false, 2),   // 1
    (0x32, false, 3),   // 2
    (0x33, false, 4),   // 3
    (0x34, false, 5),   // 4
    (0x35, false, 6),   // 5
    (0x36, false, 7),   // 6
    (0x37, false, 8),   // 7
    (0x38, false, 9),   // 8
    (0x39, false, 10),  // 9
    (0x30, false, 11),  // 0
    (0xBD, false, 12),  // - _
    (0xBB, false, 13),  // = +
    (0x08, false, 14),  // Backspace
    // Top letter row
    (0x09, false, 15),  // Tab
    (0x51, false, 16),  // Q
    (0x57, false, 17),  // W
    (0x45, false, 18),  // E
    (0x52, false, 19),  // R
    (0x54, false, 20),  // T
    (0x59, false, 21),  // Y
    (0x55, false, 22),  // U
    (0x49, false, 23),  // I
    (0x4F, false, 24),  // O
    (0x50, false, 25),  // P
    (0xDB, false, 26),  // [ {
    (0xDD, false, 27),  // ] }
    (0xDC, false, 43),  // \ |
    // Home row
    (0x14, false, 58),  // CapsLock
    (0x41, false, 30),  // A
    (0x53, false, 31),  // S
    (0x44, false, 32),  // D
    (0x46, false, 33),  // F
    (0x47, false, 34),  // G
    (0x48, false, 35),  // H
    (0x4A, false, 36),  // J
    (0x4B, false, 37),  // K
    (0x4C, false, 38),  // L
    (0xBA, false, 39),  // ; :
    (0xDE, false, 40),  // ' "
    (0x0D, false, 28),  // Enter
    // Bottom letter row
    (0xA0, false, 42),  // LShift
    (0x10, false, 42),  // Shift (generic)
    (0x5A, false, 44),  // Z
    (0x58, false, 45),  // X
    (0x43, false, 46),  // C
    (0x56, false, 47),  // V
    (0x42, false, 48),  // B
    (0x4E, false, 49),  // N
    (0x4D, false, 50),  // M
    (0xBC, false, 51),  // , <
    (0xBE, false, 52),  // . >
    (0xBF, false, 53),  // / ?
    (0xA1, false, 54),  // RShift
    // Modifiers & Space
    (0xA2, false, 29),  // LCtrl
    (0x11, false, 29),  // Ctrl (generic)
    (0x5B, true, 125),  // LWin / Super
    (0xA4, false, 56),  // LAlt
    (0x12, false, 56),  // Alt (generic)
    (0x20, false, 57),  // Space
    (0xA5, true, 100),  // RAlt / AltGr
    (0x5C, true, 126),  // RWin / Super
    (0x5D, true, 127),  // Menu / Compose
    (0xA3, true, 97),   // RCtrl
    // Navigation cluster
    (0x2C, true, 99),   // PrintScreen
    (0x91, false, 70),  // ScrollLock
    (0x13, false, 119), // Pause
    (0x2D, true, 110),  // Insert
    (0x24, true, 102),  // Home
    (0x21, true, 104),  // PageUp
    (0x2E, true, 111),  // Delete
    (0x23, true, 107),  // End
    (0x22, true, 109),  // PageDown
    // Arrow keys
    (0x26, true, 103),  // Up
    (0x28, true, 108),  // Down
    (0x25, true, 105),  // Left
    (0x27, true, 106),  // Right
    // Numpad
    (0x90, false, 69),  // NumLock
    (0x6F, true, 98),   // Numpad /
    (0x6A, false, 55),  // Numpad *
    (0x6D, false, 74),  // Numpad -
    (0x6B, false, 78),  // Numpad +
    (0x0D, true, 96),   // Numpad Enter
    (0x60, false, 82),  // Numpad 0
    (0x61, false, 79),  // Numpad 1
    (0x62, false, 80),  // Numpad 2
    (0x63, false, 81),  // Numpad 3
    (0x64, false, 75),  // Numpad 4
    (0x65, false, 76),  // Numpad 5
    (0x66, false, 77),  // Numpad 6
    (0x67, false, 71),  // Numpad 7
    (0x68, false, 72),  // Numpad 8
    (0x69, false, 73),  // Numpad 9
    (0x6E, false, 83),  // Numpad .
];

pub fn from_windows(vk: u16, scancode: u16, extended: bool) -> CanonicalKey {
    let evdev = KEY_MAP
        .iter()
        .find(|&&(v, ext, _)| v == vk && ext == extended)
        .or_else(|| KEY_MAP.iter().find(|&&(v, _, _)| v == vk))
        .map(|&(_, _, ev)| ev)
        .unwrap_or(0);

    CanonicalKey {
        vk,
        scancode,
        extended,
        evdev,
    }
}

#[allow(dead_code)]
pub fn from_linux_x11(x11_keycode: u8) -> CanonicalKey {
    let evdev = x11_keycode.saturating_sub(8) as u16;
    let (vk, extended) = KEY_MAP
        .iter()
        .find(|&&(_, _, ev)| ev == evdev)
        .map(|&(v, ext, _)| (v, ext))
        .unwrap_or((0, false));

    CanonicalKey {
        vk,
        scancode: evdev,
        extended,
        evdev,
    }
}

#[allow(dead_code)]
pub fn to_linux_x11(key: CanonicalKey) -> Option<u8> {
    let ev = if key.evdev != 0 {
        key.evdev
    } else {
        KEY_MAP
            .iter()
            .find(|&&(v, ext, _)| v == key.vk && ext == key.extended)
            .or_else(|| KEY_MAP.iter().find(|&&(v, _, _)| v == key.vk))
            .map(|&(_, _, ev)| ev)
            .unwrap_or(0)
    };
    if ev == 0 {
        None
    } else {
        Some((ev as u8).saturating_add(8))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_windows_to_linux() {
        let k = from_windows(0x41, 0x1E, false); // 'A'
        assert_eq!(k.evdev, 30);
        assert_eq!(to_linux_x11(k), Some(38));

        let k2 = from_linux_x11(38);
        assert_eq!(k2.vk, 0x41);
        assert!(!k2.extended);
    }

    #[test]
    fn extended_keys_preserved() {
        let up = from_windows(0x26, 0x48, true);
        assert_eq!(up.evdev, 103);
        assert!(up.extended);
        assert_eq!(to_linux_x11(up), Some(111));
    }
}

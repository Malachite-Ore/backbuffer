use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN, VK_A, VK_B, VK_C, VK_D, VK_DELETE, VK_DOWN, VK_E, VK_END, VK_ESCAPE,
    VK_F, VK_F1, VK_F10, VK_F11, VK_F12, VK_F13, VK_F14, VK_F15, VK_F16, VK_F17, VK_F18, VK_F19,
    VK_F2, VK_F20, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_G, VK_H, VK_HOME, VK_I,
    VK_INSERT, VK_J, VK_K, VK_L, VK_LEFT, VK_M, VK_N, VK_NEXT, VK_O, VK_P, VK_PRIOR, VK_Q, VK_R,
    VK_RETURN, VK_RIGHT, VK_S, VK_SPACE, VK_T, VK_TAB, VK_U, VK_UP, VK_V, VK_W, VK_X, VK_Y, VK_Z,
    VK_0, VK_1, VK_2, VK_3, VK_4, VK_5, VK_6, VK_7, VK_8, VK_9,
};

/// Parses a human-readable hotkey string like `"Ctrl+Shift+S"`, `"F8"`, or `"Alt+F10"`
/// into Win32 `(MOD_*, VK_*)` flags.
pub fn parse_hotkey_string(s: &str) -> Result<(u32, u32), String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err("Hotkey string cannot be empty".to_string());
    }

    let parts: Vec<&str> = trimmed.split('+').map(|p| p.trim()).collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(format!("Invalid hotkey format: '{s}'"));
    }

    let (mod_parts, key_part) = parts.split_at(parts.len() - 1);
    let mut mods: u32 = 0;

    for m in mod_parts {
        match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL.0,
            "shift" => mods |= MOD_SHIFT.0,
            "alt" => mods |= MOD_ALT.0,
            "win" | "super" => mods |= MOD_WIN.0,
            other => return Err(format!("Unknown hotkey modifier: '{other}'")),
        }
    }

    let vk = parse_vk_code(key_part[0])?;
    Ok((mods, vk))
}

fn parse_vk_code(key: &str) -> Result<u32, String> {
    let upper = key.to_ascii_uppercase();
    let vk = match upper.as_str() {
        "A" => VK_A.0,
        "B" => VK_B.0,
        "C" => VK_C.0,
        "D" => VK_D.0,
        "E" => VK_E.0,
        "F" => VK_F.0,
        "G" => VK_G.0,
        "H" => VK_H.0,
        "I" => VK_I.0,
        "J" => VK_J.0,
        "K" => VK_K.0,
        "L" => VK_L.0,
        "M" => VK_M.0,
        "N" => VK_N.0,
        "O" => VK_O.0,
        "P" => VK_P.0,
        "Q" => VK_Q.0,
        "R" => VK_R.0,
        "S" => VK_S.0,
        "T" => VK_T.0,
        "U" => VK_U.0,
        "V" => VK_V.0,
        "W" => VK_W.0,
        "X" => VK_X.0,
        "Y" => VK_Y.0,
        "Z" => VK_Z.0,
        "0" => VK_0.0,
        "1" => VK_1.0,
        "2" => VK_2.0,
        "3" => VK_3.0,
        "4" => VK_4.0,
        "5" => VK_5.0,
        "6" => VK_6.0,
        "7" => VK_7.0,
        "8" => VK_8.0,
        "9" => VK_9.0,
        "F1" => VK_F1.0,
        "F2" => VK_F2.0,
        "F3" => VK_F3.0,
        "F4" => VK_F4.0,
        "F5" => VK_F5.0,
        "F6" => VK_F6.0,
        "F7" => VK_F7.0,
        "F8" => VK_F8.0,
        "F9" => VK_F9.0,
        "F10" => VK_F10.0,
        "F11" => VK_F11.0,
        "F12" => VK_F12.0,
        "F13" => VK_F13.0,
        "F14" => VK_F14.0,
        "F15" => VK_F15.0,
        "F16" => VK_F16.0,
        "F17" => VK_F17.0,
        "F18" => VK_F18.0,
        "F19" => VK_F19.0,
        "F20" => VK_F20.0,
        "SPACE" => VK_SPACE.0,
        "ENTER" | "RETURN" => VK_RETURN.0,
        "TAB" => VK_TAB.0,
        "ESC" | "ESCAPE" => VK_ESCAPE.0,
        "INSERT" | "INS" => VK_INSERT.0,
        "DELETE" | "DEL" => VK_DELETE.0,
        "HOME" => VK_HOME.0,
        "END" => VK_END.0,
        "PAGEUP" | "PGUP" => VK_PRIOR.0,
        "PAGEDOWN" | "PGDN" => VK_NEXT.0,
        "UP" => VK_UP.0,
        "DOWN" => VK_DOWN.0,
        "LEFT" => VK_LEFT.0,
        "RIGHT" => VK_RIGHT.0,
        _ => return Err(format!("Unknown key: '{key}'")),
    };
    Ok(vk as u32)
}

/// Registers a global Win32 hotkey on `hwnd` with `MOD_NOREPEAT`.
pub fn register_global_hotkey(hwnd: HWND, id: i32, hotkey: &str) -> Result<(), String> {
    let (mods, vk) = parse_hotkey_string(hotkey)?;
    unsafe {
        RegisterHotKey(Some(hwnd), id, HOT_KEY_MODIFIERS(mods | MOD_NOREPEAT.0), vk)
            .map_err(|e| format!("RegisterHotKey('{hotkey}') failed: {e}"))
    }
}

/// Unregisters a global Win32 hotkey from `hwnd`.
pub fn unregister_global_hotkey(hwnd: HWND, id: i32) {
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), id);
    }
}

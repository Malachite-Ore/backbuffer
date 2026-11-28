use crate::model::{CaptureSettings, CoreError};
use std::path::{Path, PathBuf};
use windows::core::HSTRING;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY_CURRENT_USER, KEY_SET_VALUE,
    REG_SZ,
};

pub struct AppPaths;

impl AppPaths {
    pub fn settings_path() -> PathBuf {
        let appdata = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        appdata.join("Backbuffer").join("settings.json")
    }

    pub fn masters_dir() -> PathBuf {
        let userprofile = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        userprofile.join("Videos").join("Backbuffer")
    }
}

pub struct SettingsStore;

impl SettingsStore {
    pub fn load_from(path: &Path) -> CaptureSettings {
        match std::fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str::<CaptureSettings>(&raw).unwrap_or_default(),
            Err(_) => CaptureSettings::default(),
        }
    }

    pub fn save_to(path: &Path, settings: &CaptureSettings) -> Result<(), CoreError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp_path = path.with_extension("json.tmp");
        let serialized = serde_json::to_string_pretty(settings)?;
        std::fs::write(&tmp_path, serialized)?;
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    }
}

pub fn format_autostart_command(exe_path: &Path) -> String {
    format!("\"{}\" --minimized", exe_path.display())
}

pub fn sync_windows_run_entry(enabled: bool, exe_path: &Path) -> Result<(), CoreError> {
    const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE_NAME: &str = "Backbuffer";

    let subkey_h = HSTRING::from(RUN_SUBKEY);
    let value_h = HSTRING::from(VALUE_NAME);
    let mut hkey = Default::default();

    unsafe {
        let open_err = RegOpenKeyExW(HKEY_CURRENT_USER, &subkey_h, Some(0), KEY_SET_VALUE, &mut hkey);
        if open_err.is_err() {
            return Err(CoreError::Windows(windows::core::Error::from(open_err)));
        }

        let res = if enabled {
            let cmd = format_autostart_command(exe_path);
            let mut wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let byte_len = wide.len() * std::mem::size_of::<u16>();
            let bytes = std::slice::from_raw_parts(wide.as_mut_ptr() as *const u8, byte_len);
            RegSetValueExW(hkey, &value_h, Some(0), REG_SZ, Some(bytes))
        } else {
            RegDeleteValueW(hkey, &value_h)
        };

        let _ = RegCloseKey(hkey);

        if res.is_err() && enabled {
            return Err(CoreError::Windows(windows::core::Error::from(res)));
        }
    }
    Ok(())
}

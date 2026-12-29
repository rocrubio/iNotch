//! User settings, stored as JSON in `%APPDATA%\iNotch\settings.json`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use windows::core::HSTRING;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    #[default]
    AutoHide,
    Always,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub visibility: Visibility,
    /// Auto-hide also hides the notch while music plays.
    pub hide_during_music: bool,
    pub monochrome: bool,
    /// The light (warm gray) notch instead of the black one.
    pub light: bool,
    /// Colour mode: -1 is Multicolour (Apple's palette); 0–9 draw everything but
    /// the weather in one accent (0 is white, black on the light notch).
    pub accent: i32,
    /// Overview shows an analog clock face instead of the digital time.
    pub analog_clock: bool,
    pub show_tray_icon: bool,
    pub setup_done: bool,
    pub city: Option<crate::weather::City>,
    pub fahrenheit: bool,
    /// Ask's provider, and each provider's model, effort and base URL.
    pub ask: crate::ask::AskSettings,
    /// Keep the Ask chat after iNotch quits (encrypted).
    pub permanent_chat: bool,
    /// Panel ids in the order of the notch's panel row (see `notch::panel_order`).
    pub panel_order: Vec<i32>,
    /// Panels without a button in the panel row.
    pub hidden_panels: Vec<i32>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            visibility: Visibility::AutoHide,
            hide_during_music: false,
            monochrome: false,
            light: false,
            accent: -1,
            analog_clock: false,
            show_tray_icon: true,
            setup_done: false,
            city: None,
            fahrenheit: false,
            ask: crate::ask::AskSettings::default(),
            permanent_chat: false,
            panel_order: Vec::new(),
            hidden_panels: Vec::new(),
        }
    }
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("iNotch")
}

/// Reads `name` from the data folder as JSON (default when missing or invalid).
pub fn read_json<T: serde::de::DeserializeOwned + Default>(name: &str) -> T {
    std::fs::read(data_dir().join(name))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Writes `bytes` to `name` in the data folder: write then rename, so a crash
/// never leaves a half-written file.
pub fn write_file(name: &str, bytes: &[u8]) {
    let path = data_dir().join(name);
    let _ = std::fs::create_dir_all(data_dir());
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(tmp, path);
    }
}

pub fn write_json<T: Serialize>(name: &str, value: &T) {
    if let Ok(json) = serde_json::to_vec_pretty(value) {
        write_file(name, &json);
    }
}

// --- DPAPI: encrypted for the current Windows user -------------------------

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr() as *mut u8,
    }
}

fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    unsafe {
        let data = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        data
    }
}

/// Encrypts `bytes` so only the current Windows user can read them.
pub fn protect(bytes: &[u8], description: &str) -> Option<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &blob(bytes),
            &HSTRING::from(description),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .ok()?;
    }
    Some(take(out))
}

pub fn unprotect(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &blob(bytes),
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .ok()?;
    }
    Some(take(out))
}

fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

impl Settings {
    pub fn load() -> Settings {
        std::fs::read(settings_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let path = settings_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            // Write then rename, so a crash never leaves a half-written file.
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_settings_load_with_hide_during_music_off() {
        let s: Settings = serde_json::from_str(r#"{"visibility":"auto_hide","setup_done":true}"#).unwrap();
        assert!(!s.hide_during_music && s.setup_done);
        let s: Settings = serde_json::from_str(r#"{"hide_during_music":true}"#).unwrap();
        assert!(s.hide_during_music);
    }
}

//! Launcher settings, stored as JSON in %APPDATA%\PulseClient\settings.json.

use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    /// Memory for Minecraft in GB (1.0 - 6.0, steps of 0.5).
    pub memory_gb: f32,
    /// "dark" or "light".
    pub theme: String,
    pub close_on_start: bool,
    pub show_log: bool,
    /// Last selected profile (its id). Before profiles existed this was the Minecraft version, which is now the id of its profile.
    #[serde(alias = "version")]
    pub profile: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self { memory_gb: 2.0, theme: "dark".into(), close_on_start: true, show_log: true, profile: "26.3".into() }
    }
}

/// %APPDATA%\PulseClient (falls back to the current folder if APPDATA is missing).
pub fn data_dir() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join("PulseClient")
}

fn file() -> PathBuf {
    data_dir().join("settings.json")
}

pub fn load() -> Settings {
    fs::read_to_string(file()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save(s: &Settings) -> Result<(), String> {
    let mut s = s.clone();
    s.memory_gb = (s.memory_gb * 2.0).round().clamp(2.0, 12.0) / 2.0;
    if s.theme != "light" {
        s.theme = "dark".into();
    }
    fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
    // write to a temp file first so a crash never leaves a broken settings file
    let tmp = file().with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(&s).unwrap()).map_err(|e| e.to_string())?;
    fs::rename(&tmp, file()).map_err(|e| e.to_string())
}

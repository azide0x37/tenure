//! Where Tenure keeps its settings and its cache. Everything is under the current user's
//! profile — or beside the executable in portable mode — so no elevation is ever needed.

use std::path::PathBuf;

use tenure_core::Settings;

#[derive(Debug, Clone)]
pub struct Paths {
    pub settings: PathBuf,
    /// Generated HPROFs, unwrapped archive members and disk-backed indexes.
    pub cache: PathBuf,
    pub portable: bool,
}

impl Paths {
    /// Portable mode is a file named `tenure.portable` beside the executable: settings and
    /// cache then live in `TenureData` next to it, and nothing is written elsewhere.
    pub fn locate() -> Paths {
        let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from));
        if let Some(dir) = exe_dir.filter(|d| d.join("tenure.portable").exists()) {
            let data = dir.join("TenureData");
            return Paths { settings: data.join("settings.toml"), cache: data.join("cache"), portable: true };
        }
        let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let (config, cache) = if cfg!(windows) {
            let roaming = var("APPDATA").unwrap_or_else(|| PathBuf::from("."));
            let local = var("LOCALAPPDATA").unwrap_or_else(|| roaming.clone());
            (roaming.join("Tenure"), local.join("Tenure").join("cache"))
        } else {
            let home = var("HOME").unwrap_or_else(|| PathBuf::from("."));
            (var("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")).join("tenure"), var("XDG_CACHE_HOME").unwrap_or_else(|| home.join(".cache")).join("tenure"))
        };
        Paths { settings: config.join("settings.toml"), cache, portable: false }
    }

    pub fn load(&self) -> Settings {
        std::fs::read_to_string(&self.settings).ok().and_then(|text| toml::from_str(&text).ok()).unwrap_or_default()
    }

    /// Written to a temporary file and renamed, so a crash cannot leave half a settings file.
    pub fn save(&self, settings: &Settings) {
        let Ok(text) = toml::to_string_pretty(settings) else { return };
        if let Some(dir) = self.settings.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.settings.with_extension("toml.tmp");
        if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &self.settings).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

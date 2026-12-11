use serde::{Deserialize, Serialize};
use std::{fs, path::Path};

/// Server used until the user sets another one (override at build time with DDRGG_URL).
pub const DEFAULT_SERVER: &str = match option_env!("DDRGG_URL") {
    Some(url) => url,
    None => "http://localhost:3000",
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub server_url: String,
    /// Upload every game (ranked, normal…), not only custom games.
    pub upload_all_games: bool,
    /// Exact lockfile path, for unusual installs.
    pub lockfile: Option<String>,
    /// Autostart is switched on once, at the first launch.
    pub autostart_initialized: bool,
    /// The "still running in the tray" notice was shown after the first close.
    pub close_hint_shown: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            server_url: DEFAULT_SERVER.to_owned(),
            upload_all_games: true,
            lockfile: None,
            autostart_initialized: false,
            close_hint_shown: false,
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(path, serde_json::to_vec_pretty(self)?)
    }

    pub fn server(&self) -> String {
        self.server_url.trim().trim_end_matches('/').to_owned()
    }
}

// ---- device token in the OS keychain ----

const SERVICE: &str = "gg.ddr.recorder";
const ACCOUNT: &str = "device-token";

fn entry() -> Option<keyring::Entry> {
    keyring::Entry::new(SERVICE, ACCOUNT).ok()
}

pub fn load_token() -> Option<String> {
    entry()?.get_password().ok().filter(|t| !t.is_empty())
}

pub fn save_token(token: &str) -> Result<(), String> {
    entry()
        .ok_or("키체인을 열 수 없습니다.")?
        .set_password(token)
        .map_err(|e| format!("키체인에 저장할 수 없습니다: {e}"))
}

pub fn delete_token() {
    if let Some(e) = entry() {
        let _ = e.delete_credential();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x/settings.json");
        assert_eq!(Settings::load(&path), Settings::default());
        let s = Settings {
            server_url: "https://ddr.example/ ".into(),
            ..Settings::default()
        };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        assert_eq!(s.server(), "https://ddr.example");
        // Missing fields fall back to defaults.
        std::fs::write(&path, br#"{"uploadAllGames": false}"#).unwrap();
        let partial = Settings::load(&path);
        assert!(!partial.upload_all_games);
        assert_eq!(partial.server_url, DEFAULT_SERVER);
    }
}

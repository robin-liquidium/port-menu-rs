use crate::model::{BUNDLE_ID, RefreshInterval};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserConfig {
    #[serde(default = "default_refresh_secs")]
    pub refresh_interval_secs: u64,
    #[serde(default)]
    pub hidden_owner_ids: Vec<String>,
}

fn default_refresh_secs() -> u64 {
    RefreshInterval::default().secs()
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            refresh_interval_secs: default_refresh_secs(),
            hidden_owner_ids: Vec::new(),
        }
    }
}

impl UserConfig {
    pub fn config_path() -> Option<PathBuf> {
        home_dir().map(|h| h.join(".config").join("port-menu").join("config.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        Self::load_from(&path).unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> io::Result<Self> {
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Update `refresh_interval_secs` in-place while preserving any concurrent manual edits
    /// (such as `hidden_owner_ids`). Refuses to overwrite an unparsable config file and writes atomically.
    pub fn persist_refresh_interval(&mut self, secs: u64) -> io::Result<()> {
        let Some(path) = Self::config_path() else {
            self.refresh_interval_secs = secs;
            return Ok(());
        };
        self.persist_refresh_interval_at(&path, secs)
    }

    pub fn persist_refresh_interval_at(&mut self, path: &Path, secs: u64) -> io::Result<()> {
        let mut latest = if path.exists() {
            Self::load_from(path)?
        } else {
            self.clone()
        };
        latest.refresh_interval_secs = secs;
        Self::write_atomic(path, &latest)?;
        *self = latest;
        Ok(())
    }

    fn write_atomic(path: &Path, cfg: &Self) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(cfg).map_err(io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, path)
    }

    pub fn refresh_interval(&self) -> RefreshInterval {
        RefreshInterval::from_secs(self.refresh_interval_secs)
    }
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

pub fn launch_agent_path() -> Option<PathBuf> {
    home_dir().map(|h| {
        h.join("Library")
            .join("LaunchAgents")
            .join(format!("{BUNDLE_ID}.plist"))
    })
}

pub fn is_launch_at_login_enabled() -> bool {
    launch_agent_path().is_some_and(|p| p.exists())
}

pub fn set_launch_at_login(enabled: bool, executable_path: &Path) -> io::Result<()> {
    let Some(plist_path) = launch_agent_path() else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "HOME directory not set",
        ));
    };

    if enabled {
        if let Some(parent) = plist_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let exe = executable_path
            .to_string_lossy()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{BUNDLE_ID}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>ProcessType</key>
    <string>Background</string>
</dict>
</plist>
"#
        );
        let tmp = plist_path.with_extension("plist.tmp");
        fs::write(&tmp, plist)?;
        fs::rename(&tmp, &plist_path)?;
        // Clear any prior launchd disabled override for this label without spawning a duplicate instance.
        let uid = crate::darwin::current_uid();
        let _ = Command::new("/bin/launchctl")
            .args(["enable", &format!("gui/{uid}/{BUNDLE_ID}")])
            .status();
    } else if plist_path.exists() {
        // Delete only the plist: calling `launchctl unload` would SIGTERM a running launchd-started
        // watcher, and `-w` writes a persistent disabled flag outside the plist.
        fs::remove_file(&plist_path)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_interval_save_preserves_hidden_owners_and_rejects_corrupt_json() {
        let dir = std::env::temp_dir().join(format!("port-menu-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");

        // User edits config.json manually while app is running
        fs::write(
            &path,
            r#"{"refresh_interval_secs":5,"hidden_owner_ids":["app:com.example.foo"]}"#,
        )
        .unwrap();

        let mut cfg = UserConfig::default();
        cfg.persist_refresh_interval_at(&path, 10).unwrap();
        assert_eq!(cfg.refresh_interval_secs, 10);
        assert_eq!(cfg.hidden_owner_ids, vec!["app:com.example.foo"]);

        let reloaded = UserConfig::load_from(&path).unwrap();
        assert_eq!(reloaded, cfg);

        // Invalid JSON must NOT be overwritten
        fs::write(&path, "{broken json").unwrap();
        assert!(cfg.persist_refresh_interval_at(&path, 30).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{broken json");

        let _ = fs::remove_dir_all(&dir);
    }
}

use crate::ipc::HiddenItemInfo;
use crate::model::{BUNDLE_ID, RefreshInterval};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedHiddenOwner {
    pub owner_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub until_unix_secs: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserConfig {
    #[serde(default = "default_refresh_secs")]
    pub refresh_interval_secs: u64,
    #[serde(default)]
    pub hidden_owner_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_until: Vec<TimedHiddenOwner>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hidden_labels: BTreeMap<String, String>,
}

fn default_refresh_secs() -> u64 {
    RefreshInterval::default().secs()
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            refresh_interval_secs: default_refresh_secs(),
            hidden_owner_ids: Vec::new(),
            hidden_until: Vec::new(),
            hidden_labels: BTreeMap::new(),
        }
    }
}

fn display_label_for_owner(owner_id: &str, saved: Option<&str>) -> String {
    if let Some(label) = saved
        && !label.trim().is_empty()
    {
        return label.to_string();
    }
    owner_id
        .split_once(':')
        .map(|(_, rest)| rest.to_string())
        .unwrap_or_else(|| owner_id.to_string())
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

    pub fn is_owner_hidden(&self, owner_id: &str, now_secs: i64) -> bool {
        if self.hidden_owner_ids.iter().any(|h| h == owner_id) {
            return true;
        }
        self.hidden_until
            .iter()
            .any(|h| h.owner_id == owner_id && h.until_unix_secs > now_secs)
    }

    pub fn prune_expired_hides(&mut self, now_secs: i64) -> bool {
        let before = self.hidden_until.len();
        self.hidden_until.retain(|h| h.until_unix_secs > now_secs);
        self.hidden_until.len() != before
    }

    pub fn active_hidden_items(&self, now_secs: i64) -> Vec<HiddenItemInfo> {
        let mut items = Vec::new();
        for owner_id in &self.hidden_owner_ids {
            let label = display_label_for_owner(
                owner_id,
                self.hidden_labels.get(owner_id).map(String::as_str),
            );
            items.push(HiddenItemInfo {
                owner_id: owner_id.clone(),
                label,
                until_unix_secs: None,
            });
        }
        for timed in &self.hidden_until {
            if timed.until_unix_secs <= now_secs
                || self.hidden_owner_ids.iter().any(|h| h == &timed.owner_id)
            {
                continue;
            }
            let label = display_label_for_owner(
                &timed.owner_id,
                timed
                    .label
                    .as_deref()
                    .or_else(|| self.hidden_labels.get(&timed.owner_id).map(String::as_str)),
            );
            items.push(HiddenItemInfo {
                owner_id: timed.owner_id.clone(),
                label,
                until_unix_secs: Some(timed.until_unix_secs),
            });
        }
        items.sort_by_key(|a| a.label.to_lowercase());
        items
    }

    fn mutate_and_persist(&mut self, path: &Path, mutator: impl FnOnce(&mut Self)) -> io::Result<()> {
        let mut latest = if path.exists() {
            Self::load_from(path)?
        } else {
            self.clone()
        };
        mutator(&mut latest);
        Self::write_atomic(path, &latest)?;
        *self = latest;
        Ok(())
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
        self.mutate_and_persist(path, |cfg| {
            cfg.refresh_interval_secs = secs;
        })
    }

    pub fn persist_hide_owner(
        &mut self,
        owner_id: &str,
        label: &str,
        until_unix_secs: Option<i64>,
        now_secs: i64,
    ) -> io::Result<()> {
        let Some(path) = Self::config_path() else {
            Self::apply_hide_owner(self, owner_id, label, until_unix_secs, now_secs);
            return Ok(());
        };
        self.persist_hide_owner_at(&path, owner_id, label, until_unix_secs, now_secs)
    }

    pub fn persist_hide_owner_at(
        &mut self,
        path: &Path,
        owner_id: &str,
        label: &str,
        until_unix_secs: Option<i64>,
        now_secs: i64,
    ) -> io::Result<()> {
        self.mutate_and_persist(path, |cfg| {
            Self::apply_hide_owner(cfg, owner_id, label, until_unix_secs, now_secs);
        })
    }

    fn apply_hide_owner(
        cfg: &mut Self,
        owner_id: &str,
        label: &str,
        until_unix_secs: Option<i64>,
        now_secs: i64,
    ) {
        cfg.prune_expired_hides(now_secs);
        cfg.hidden_until.retain(|h| h.owner_id != owner_id);
        match until_unix_secs {
            None => {
                if !cfg.hidden_owner_ids.iter().any(|h| h == owner_id) {
                    cfg.hidden_owner_ids.push(owner_id.to_string());
                }
                if !label.trim().is_empty() {
                    cfg.hidden_labels
                        .insert(owner_id.to_string(), label.to_string());
                }
            }
            Some(until) if until > now_secs => {
                cfg.hidden_owner_ids.retain(|h| h != owner_id);
                cfg.hidden_labels.remove(owner_id);
                cfg.hidden_until.push(TimedHiddenOwner {
                    owner_id: owner_id.to_string(),
                    label: (!label.trim().is_empty()).then(|| label.to_string()),
                    until_unix_secs: until,
                });
            }
            Some(_) => {}
        }
    }

    pub fn persist_unhide_owner(&mut self, owner_id: &str, now_secs: i64) -> io::Result<()> {
        let Some(path) = Self::config_path() else {
            Self::apply_unhide_owner(self, owner_id, now_secs);
            return Ok(());
        };
        self.persist_unhide_owner_at(&path, owner_id, now_secs)
    }

    pub fn persist_unhide_owner_at(
        &mut self,
        path: &Path,
        owner_id: &str,
        now_secs: i64,
    ) -> io::Result<()> {
        self.mutate_and_persist(path, |cfg| {
            Self::apply_unhide_owner(cfg, owner_id, now_secs);
        })
    }

    fn apply_unhide_owner(cfg: &mut Self, owner_id: &str, now_secs: i64) {
        cfg.prune_expired_hides(now_secs);
        cfg.hidden_owner_ids.retain(|h| h != owner_id);
        cfg.hidden_until.retain(|h| h.owner_id != owner_id);
        cfg.hidden_labels.remove(owner_id);
    }

    pub fn persist_unhide_all(&mut self) -> io::Result<()> {
        let Some(path) = Self::config_path() else {
            self.hidden_owner_ids.clear();
            self.hidden_until.clear();
            self.hidden_labels.clear();
            return Ok(());
        };
        self.persist_unhide_all_at(&path)
    }

    pub fn persist_unhide_all_at(&mut self, path: &Path) -> io::Result<()> {
        self.mutate_and_persist(path, |cfg| {
            cfg.hidden_owner_ids.clear();
            cfg.hidden_until.clear();
            cfg.hidden_labels.clear();
        })
    }

    pub fn persist_pruned_hides(&mut self, now_secs: i64) -> io::Result<()> {
        let Some(path) = Self::config_path() else {
            self.prune_expired_hides(now_secs);
            return Ok(());
        };
        self.mutate_and_persist(&path, |cfg| {
            cfg.prune_expired_hides(now_secs);
        })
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

    #[test]
    fn hide_forever_timed_and_unhide_round_trip() {
        let dir = std::env::temp_dir().join(format!("port-menu-hide-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let now = 1_700_000_000;

        let mut cfg = UserConfig::default();
        // Hide syncthing forever
        cfg.persist_hide_owner_at(&path, "launchd:com.robin.syncthing-rs", "syncthing-rs", None, now)
            .unwrap();
        assert!(cfg.is_owner_hidden("launchd:com.robin.syncthing-rs", now));

        // Hide dev server for 2 hours
        cfg.persist_hide_owner_at(&path, "project:/tmp/web", "web", Some(now + 7200), now)
            .unwrap();
        assert!(cfg.is_owner_hidden("project:/tmp/web", now + 3600));
        assert!(!cfg.is_owner_hidden("project:/tmp/web", now + 7200));

        let items = cfg.active_hidden_items(now + 100);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].label, "syncthing-rs");
        assert_eq!(items[0].until_unix_secs, None);
        assert_eq!(items[1].label, "web");
        assert_eq!(items[1].until_unix_secs, Some(now + 7200));

        // Unhide one
        cfg.persist_unhide_owner_at(&path, "launchd:com.robin.syncthing-rs", now + 100)
            .unwrap();
        assert!(!cfg.is_owner_hidden("launchd:com.robin.syncthing-rs", now + 100));
        assert!(cfg.is_owner_hidden("project:/tmp/web", now + 100));

        // Unhide all
        cfg.persist_unhide_all_at(&path).unwrap();
        assert!(cfg.active_hidden_items(now + 100).is_empty());

        let reloaded = UserConfig::load_from(&path).unwrap();
        assert_eq!(reloaded, cfg);

        let _ = fs::remove_dir_all(&dir);
    }
}

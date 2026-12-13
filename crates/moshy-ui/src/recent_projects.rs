use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const MAX_RECENT_PROJECTS: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentProjectEntry {
    pub name: String,
    pub path: PathBuf,
    #[serde(default)]
    pub format_label: String,
    #[serde(default)]
    pub last_opened_secs: u64,
}

#[derive(Debug, Clone)]
pub struct RecentProjectsStore {
    store_path: PathBuf,
    entries: Vec<RecentProjectEntry>,
}

impl RecentProjectsStore {
    /// Returns `<app_dir>\recent_projects.json`.
    pub fn default_store_path() -> PathBuf {
        moshy_core::process::resolve_app_base_dir().join("recent_projects.json")
    }

    /// Legacy `%APPDATA%\Moshy\recent_projects.json` path used for one-time migration.
    fn legacy_appdata_store_path() -> Option<PathBuf> {
        std::env::var("APPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|b| PathBuf::from(b).join("Moshy").join("recent_projects.json"))
    }

    pub fn load() -> Self {
        let store_path = Self::default_store_path();
        if !store_path.exists() {
            if let Some(legacy) = Self::legacy_appdata_store_path() {
                if legacy.is_file() {
                    let migrated = Self::load_from(legacy);
                    let store = Self {
                        store_path,
                        entries: migrated.entries,
                    };
                    let _ = store.save();
                    return store;
                }
            }
        }
        Self::load_from(store_path)
    }

    pub fn load_from(store_path: PathBuf) -> Self {
        let entries = match std::fs::read_to_string(&store_path) {
            Ok(raw) => serde_json::from_str::<Vec<RecentProjectEntry>>(&raw).unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        Self {
            store_path,
            entries,
        }
    }

    pub fn entries(&self) -> &[RecentProjectEntry] {
        &self.entries
    }

    pub fn save(&self) -> std::io::Result<()> {
        if let Some(parent) = self.store_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&self.entries)
            .map_err(std::io::Error::other)?;
        let tmp_path = self.store_path.with_extension("json.tmp");
        {
            let mut file = std::fs::File::create(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.flush()?;
        }
        std::fs::rename(&tmp_path, &self.store_path)
    }

    pub fn record(
        &mut self,
        name: impl Into<String>,
        path: PathBuf,
        format_label: impl Into<String>,
    ) {
        let norm_new = normalize_path_key(&path);
        self.entries
            .retain(|entry| normalize_path_key(&entry.path) != norm_new);

        let last_opened_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        self.entries.insert(
            0,
            RecentProjectEntry {
                name: name.into(),
                path,
                format_label: format_label.into(),
                last_opened_secs,
            },
        );
        self.entries.truncate(MAX_RECENT_PROJECTS);
    }

    pub fn remove_path(&mut self, path: &Path) -> bool {
        let norm = normalize_path_key(path);
        let before = self.entries.len();
        self.entries
            .retain(|entry| normalize_path_key(&entry.path) != norm);
        self.entries.len() != before
    }

    #[allow(dead_code)]
    pub fn remove_missing(&mut self) -> usize {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.path.exists());
        before - self.entries.len()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

fn normalize_path_key(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = resolved.to_string_lossy().replace('/', "\\");
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_recent_projects_dedup_ordering_and_cap() {
        let temp_dir = std::env::temp_dir().join(format!(
            "moshy_recent_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let store_file = temp_dir.join("recent_projects.json");

        let mut store = RecentProjectsStore::load_from(store_file.clone());
        for i in 0..10 {
            let p = temp_dir.join(format!("proj_{i}.moshy"));
            std::fs::write(&p, "{}").unwrap();
            store.record(format!("Project {i}"), p, "1280×720 • 30 fps");
        }

        // Capped at MAX_RECENT_PROJECTS (8), most recent first (9 down to 2)
        assert_eq!(store.entries().len(), MAX_RECENT_PROJECTS);
        assert_eq!(store.entries()[0].name, "Project 9");
        assert_eq!(store.entries()[7].name, "Project 2");

        // Re-opening Project 4 moves it to index 0 without duplicating
        let p4 = temp_dir.join("proj_4.moshy");
        store.record("Project 4", p4.clone(), "1920×1080 • 60 fps");
        assert_eq!(store.entries().len(), MAX_RECENT_PROJECTS);
        assert_eq!(store.entries()[0].name, "Project 4");
        assert_eq!(store.entries()[0].format_label, "1920×1080 • 60 fps");

        // Save and reload from JSON
        store.save().unwrap();
        let mut reloaded = RecentProjectsStore::load_from(store_file);
        assert_eq!(reloaded.entries(), store.entries());

        // Remove missing file from disk and test remove_missing + remove_path
        std::fs::remove_file(&p4).unwrap();
        let removed = reloaded.remove_missing();
        assert_eq!(removed, 1);
        assert_eq!(reloaded.entries().len(), MAX_RECENT_PROJECTS - 1);

        let p9 = temp_dir.join("proj_9.moshy");
        assert!(reloaded.remove_path(&p9));
        assert_eq!(reloaded.entries().len(), MAX_RECENT_PROJECTS - 2);

        reloaded.clear();
        assert!(reloaded.entries().is_empty());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}

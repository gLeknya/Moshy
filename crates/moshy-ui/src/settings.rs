use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use moshy_core::media::PreviewQuality;
use moshy_core::process::{resolve_app_base_dir, HardwareEncoder};
use serde::{Deserialize, Serialize};

pub const MIN_AUTOSAVE_INTERVAL_SECS: u32 = 15;
pub const MAX_AUTOSAVE_INTERVAL_SECS: u32 = 600;
pub const DEFAULT_AUTOSAVE_INTERVAL_SECS: u32 = 45;
pub const DEFAULT_RAM_CACHE_LIMIT_MB: u32 = 256;
pub const RAM_CACHE_LIMIT_OPTIONS_MB: [u32; 4] = [128, 256, 512, 1024];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum UiLanguage {
    #[default]
    Ru,
    En,
}

impl UiLanguage {
    pub fn is_ru(self) -> bool {
        matches!(self, Self::Ru)
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Ru => 0,
            Self::En => 1,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::En,
            _ => Self::Ru,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StartupBehavior {
    #[default]
    EmptyProject,
    OpenLastProject,
}

impl StartupBehavior {
    pub fn to_index(self) -> i32 {
        match self {
            Self::EmptyProject => 0,
            Self::OpenLastProject => 1,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::OpenLastProject,
            _ => Self::EmptyProject,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PreferredEncoder {
    #[default]
    AutoNvencFirst,
    CpuLibx264Only,
}

impl PreferredEncoder {
    pub fn to_index(self) -> i32 {
        match self {
            Self::AutoNvencFirst => 0,
            Self::CpuLibx264Only => 1,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::CpuLibx264Only,
            _ => Self::AutoNvencFirst,
        }
    }

    pub fn resolve(self, detected: HardwareEncoder) -> HardwareEncoder {
        match self {
            Self::AutoNvencFirst => detected,
            Self::CpuLibx264Only => HardwareEncoder::Libx264,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ExportDirMode {
    #[default]
    LastUsed,
    ProjectFolder,
    Custom { path: PathBuf },
}

impl ExportDirMode {
    pub fn to_index(&self) -> i32 {
        match self {
            Self::LastUsed => 0,
            Self::ProjectFolder => 1,
            Self::Custom { .. } => 2,
        }
    }

    pub fn custom_path(&self) -> Option<&Path> {
        match self {
            Self::Custom { path } => Some(path.as_path()),
            _ => None,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_autosave_interval_secs() -> u32 {
    DEFAULT_AUTOSAVE_INTERVAL_SECS
}

fn default_ram_cache_limit_mb() -> u32 {
    DEFAULT_RAM_CACHE_LIMIT_MB
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub language: UiLanguage,
    pub projects_dir: Option<PathBuf>,
    #[serde(default = "default_true")]
    pub autosave_enabled: bool,
    #[serde(default = "default_autosave_interval_secs")]
    pub autosave_interval_secs: u32,
    pub startup_behavior: StartupBehavior,
    pub default_preview_quality: PreviewQuality,
    #[serde(default = "default_ram_cache_limit_mb")]
    pub ram_cache_limit_mb: u32,
    #[serde(default = "default_true")]
    pub show_frame_badge: bool,
    pub ffmpeg_path: Option<PathBuf>,
    pub ffprobe_path: Option<PathBuf>,
    pub preferred_encoder: PreferredEncoder,
    pub default_export_dir_mode: ExportDirMode,
    pub last_export_dir: Option<PathBuf>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: UiLanguage::Ru,
            projects_dir: None,
            autosave_enabled: true,
            autosave_interval_secs: DEFAULT_AUTOSAVE_INTERVAL_SECS,
            startup_behavior: StartupBehavior::EmptyProject,
            default_preview_quality: PreviewQuality::Div2,
            ram_cache_limit_mb: DEFAULT_RAM_CACHE_LIMIT_MB,
            show_frame_badge: true,
            ffmpeg_path: None,
            ffprobe_path: None,
            preferred_encoder: PreferredEncoder::AutoNvencFirst,
            default_export_dir_mode: ExportDirMode::LastUsed,
            last_export_dir: None,
        }
    }
}

impl AppSettings {
    /// Returns `<app_dir>\settings.json`.
    pub fn default_path() -> PathBuf {
        resolve_app_base_dir().join("settings.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::default_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let mut settings = match std::fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str::<AppSettings>(&raw).unwrap_or_default(),
            Err(_) => AppSettings::default(),
        };
        settings.normalize();
        settings
    }

    pub fn normalize(&mut self) {
        self.autosave_interval_secs = self
            .autosave_interval_secs
            .clamp(MIN_AUTOSAVE_INTERVAL_SECS, MAX_AUTOSAVE_INTERVAL_SECS);
        if !RAM_CACHE_LIMIT_OPTIONS_MB.contains(&self.ram_cache_limit_mb) {
            self.ram_cache_limit_mb = DEFAULT_RAM_CACHE_LIMIT_MB;
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::default_path())
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let mut tmp_os = path.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp_path = PathBuf::from(tmp_os);
        {
            let mut file = std::fs::File::create(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.flush()?;
        }
        std::fs::rename(&tmp_path, path)
    }

    pub fn autosave_interval(&self) -> Duration {
        Duration::from_secs(
            self.autosave_interval_secs
                .clamp(MIN_AUTOSAVE_INTERVAL_SECS, MAX_AUTOSAVE_INTERVAL_SECS) as u64,
        )
    }

    pub fn ram_cache_limit_bytes(&self) -> usize {
        (self.ram_cache_limit_mb as usize) * 1024 * 1024
    }

    pub fn ram_cache_index(&self) -> i32 {
        match self.ram_cache_limit_mb {
            128 => 0,
            256 => 1,
            512 => 2,
            1024 => 3,
            _ => 1,
        }
    }

    pub fn set_ram_cache_index(&mut self, idx: i32) {
        self.ram_cache_limit_mb = match idx {
            0 => 128,
            1 => 256,
            2 => 512,
            3 => 1024,
            _ => DEFAULT_RAM_CACHE_LIMIT_MB,
        };
    }

    pub fn effective_projects_dir(&self, default_dir: &Path) -> PathBuf {
        self.projects_dir
            .clone()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| default_dir.to_path_buf())
    }

    pub fn effective_export_dir(
        &self,
        project_path: Option<&Path>,
        fallback_dir: &Path,
    ) -> PathBuf {
        match &self.default_export_dir_mode {
            ExportDirMode::LastUsed => self
                .last_export_dir
                .clone()
                .filter(|p| p.is_dir())
                .or_else(|| project_path.and_then(|p| p.parent()).map(Path::to_path_buf))
                .unwrap_or_else(|| fallback_dir.to_path_buf()),
            ExportDirMode::ProjectFolder => project_path
                .and_then(|p| p.parent())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| fallback_dir.to_path_buf()),
            ExportDirMode::Custom { path } => {
                if !path.as_os_str().is_empty() && path.is_dir() {
                    path.clone()
                } else {
                    fallback_dir.to_path_buf()
                }
            }
        }
    }
}

/// Recursively computes the total byte size of all files inside `dir`.
pub fn calculate_dir_size_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir() {
            total = total.saturating_add(calculate_dir_size_bytes(&entry.path()));
        }
    }
    total
}

/// Safely removes all files and subdirectories inside `dir` without removing `dir` itself.
/// Returns the approximate number of bytes freed.
pub fn clear_dir_contents(dir: &Path) -> std::io::Result<u64> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut freed = 0u64;
    for entry in std::fs::read_dir(dir)? {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        if path.is_dir() {
            let sub = calculate_dir_size_bytes(&path);
            if std::fs::remove_dir_all(&path).is_ok() {
                freed = freed.saturating_add(sub);
            }
        } else {
            let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if std::fs::remove_file(&path).is_ok() {
                freed = freed.saturating_add(len);
            }
        }
    }
    Ok(freed)
}

pub fn format_size_mb(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    format!("{mb:.1} MB")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn settings_roundtrip_and_missing_fields_use_defaults() {
        let dir = make_temp_dir("moshy_settings_test");
        let file = dir.join("settings.json");

        // Partial JSON missing most fields -> must deserialize cleanly with defaults
        std::fs::write(&file, r#"{"language":"En","autosave_interval_secs":5}"#).unwrap();
        let loaded = AppSettings::load_from(&file);
        assert_eq!(loaded.language, UiLanguage::En);
        // Out-of-range interval clamped to MIN_AUTOSAVE_INTERVAL_SECS (15)
        assert_eq!(loaded.autosave_interval_secs, MIN_AUTOSAVE_INTERVAL_SECS);
        assert!(loaded.autosave_enabled);
        assert_eq!(loaded.startup_behavior, StartupBehavior::EmptyProject);
        assert_eq!(loaded.default_preview_quality, PreviewQuality::Div2);
        assert_eq!(loaded.ram_cache_limit_mb, DEFAULT_RAM_CACHE_LIMIT_MB);
        assert!(loaded.show_frame_badge);
        assert_eq!(loaded.preferred_encoder, PreferredEncoder::AutoNvencFirst);
        assert_eq!(loaded.default_export_dir_mode, ExportDirMode::LastUsed);

        // Save full customized settings and reload
        let custom = AppSettings {
            language: UiLanguage::Ru,
            projects_dir: Some(PathBuf::from(r"D:\MoshyProjects")),
            autosave_enabled: false,
            autosave_interval_secs: 120,
            startup_behavior: StartupBehavior::OpenLastProject,
            default_preview_quality: PreviewQuality::Div4,
            ram_cache_limit_mb: 512,
            show_frame_badge: false,
            ffmpeg_path: Some(PathBuf::from(r"C:\tools\ffmpeg.exe")),
            ffprobe_path: Some(PathBuf::from(r"C:\tools\ffprobe.exe")),
            preferred_encoder: PreferredEncoder::CpuLibx264Only,
            default_export_dir_mode: ExportDirMode::Custom {
                path: PathBuf::from(r"D:\Exports"),
            },
            last_export_dir: Some(PathBuf::from(r"D:\Last")),
        };
        custom.save_to(&file).unwrap();
        let reloaded = AppSettings::load_from(&file);
        assert_eq!(reloaded, custom);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn calculate_and_clear_cache_dir_works() {
        let dir = make_temp_dir("moshy_cache_dir_test");
        let sub = dir.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.join("a.bin"), vec![1u8; 1024]).unwrap();
        std::fs::write(sub.join("b.bin"), vec![2u8; 2048]).unwrap();

        let before = calculate_dir_size_bytes(&dir);
        assert_eq!(before, 3072);

        let freed = clear_dir_contents(&dir).unwrap();
        assert_eq!(freed, 3072);
        assert!(dir.is_dir(), "root cache dir itself must remain");
        assert_eq!(calculate_dir_size_bytes(&dir), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

use std::path::{Path, PathBuf};
use std::process::Command;

/// Returns the Inno Setup silent-update CLI flags used for seamless self-updates.
pub fn build_silent_update_args() -> [&'static str; 3] {
    ["/SILENT", "/CLOSEAPPLICATIONS", "/RESTARTAPPLICATIONS"]
}

/// Launches the downloaded `Moshy-Setup-x64.exe` in silent mode with automatic
/// application close/restart, then exits the current process.
#[allow(dead_code)]
pub fn launch_installer_update(setup_exe_path: &Path) -> std::io::Result<()> {
    Command::new(setup_exe_path)
        .args(build_silent_update_args())
        .spawn()?;
    std::process::exit(0);
}

/// Extracts the first existing `.moshy` project file path from CLI arguments
/// (typically `std::env::args().skip(1)` when launched via Windows Explorer double-click).
pub fn find_startup_moshy_file<I, S>(args: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    for arg in args {
        let trimmed = arg.as_ref().trim().trim_matches('"');
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        let is_moshy = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("moshy"));
        if is_moshy && path.is_file() {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn test_build_silent_update_args_matches_inno_setup() {
        let args = build_silent_update_args();
        assert_eq!(
            args,
            ["/SILENT", "/CLOSEAPPLICATIONS", "/RESTARTAPPLICATIONS"]
        );
    }

    #[test]
    fn test_find_startup_moshy_file_parses_existing_moshy_arg() {
        let temp_dir = std::env::temp_dir().join(format!(
            "moshy_cli_arg_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let proj = temp_dir.join("demo.moshy");
        let other = temp_dir.join("video.mp4");
        let missing = temp_dir.join("missing.moshy");
        std::fs::write(&proj, "{}").unwrap();
        std::fs::write(&other, "0").unwrap();

        let args = [
            "--some-flag".to_string(),
            other.to_string_lossy().into_owned(),
            missing.to_string_lossy().into_owned(),
            format!("\"{}\"", proj.to_string_lossy()),
        ];
        assert_eq!(find_startup_moshy_file(args), Some(proj));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}

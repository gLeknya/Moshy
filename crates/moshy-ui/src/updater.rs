use std::path::{Path, PathBuf};
use std::process::Command;

/// Returns the Inno Setup silent-update CLI flags used for seamless self-updates.
pub fn build_silent_update_args() -> [&'static str; 3] {
    ["/SILENT", "/CLOSEAPPLICATIONS", "/RESTARTAPPLICATIONS"]
}

pub const GITHUB_REPO_URL: &str = "https://github.com/gLeknya/Moshy";
pub const GITHUB_RELEASES_LATEST_URL: &str =
    "https://github.com/gLeknya/Moshy/releases/latest";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpToDate { version: String },
    Available { latest: String, url: String },
    Error(String),
}

pub fn parse_semver_tuple(raw: &str) -> Option<(u64, u64, u64)> {
    let cleaned = raw.trim().trim_start_matches('v').trim_start_matches('V');
    let base = cleaned.split(['-', '+']).next()?;
    let mut parts = base.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

/// Extracts `(tag, release_url)` from HTTP response headers containing a
/// `Location: .../releases/tag/<tag>` header (case-insensitive).
pub fn parse_latest_release_location(headers: &str) -> Option<(String, String)> {
    for line in headers.lines() {
        let trimmed = line.trim();
        let Some((name, value)) = trimmed.split_once(':') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("location") {
            continue;
        }
        let loc = value.trim();
        if let Some((_, after_tag)) = loc.split_once("/releases/tag/") {
            let tag = after_tag
                .split(['/', '?', '#'])
                .next()
                .unwrap_or("")
                .trim();
            if !tag.is_empty() {
                let url = format!("{GITHUB_REPO_URL}/releases/tag/{tag}");
                return Some((tag.to_string(), url));
            }
        }
    }
    None
}

/// Evaluates raw HTTP response headers from `https://github.com/gLeknya/Moshy/releases/latest`.
pub fn parse_redirect_response(headers: &str, current_version: &str) -> UpdateCheckResult {
    let first_status_line = headers
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("HTTP/"))
        .unwrap_or("");

    if first_status_line.contains(" 404 ") || first_status_line.ends_with(" 404") {
        return UpdateCheckResult::UpToDate {
            version: current_version.to_string(),
        };
    }

    if let Some((tag, url)) = parse_latest_release_location(headers) {
        let normalized_tag = tag.trim_start_matches(['v', 'V']).to_string();
        return match (parse_semver_tuple(current_version), parse_semver_tuple(&tag)) {
            (Some(cur), Some(latest)) if latest > cur => UpdateCheckResult::Available {
                latest: normalized_tag,
                url,
            },
            _ => UpdateCheckResult::UpToDate {
                version: current_version.to_string(),
            },
        };
    }

    // Redirected to /releases (without /tag/) means no published releases yet.
    for line in headers.lines() {
        let trimmed = line.trim();
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("location")
                && value.trim().ends_with("/releases")
            {
                return UpdateCheckResult::UpToDate {
                    version: current_version.to_string(),
                };
            }
        }
    }

    let lower = headers.to_ascii_lowercase();
    if lower.contains("rate limit") || first_status_line.contains(" 429 ") {
        return UpdateCheckResult::Error("GitHub rate limit exceeded".to_string());
    }

    UpdateCheckResult::Error("Could not read release redirect".to_string())
}

pub fn check_github_update(current_version: &str) -> UpdateCheckResult {
    use moshy_core::process::{configure_no_window, ChildGuard};
    use std::process::Stdio;

    let mut cmd = Command::new("curl.exe");
    cmd.args([
        "-sI",
        "--max-time",
        "10",
        "-H",
        "User-Agent: Moshy-Updater",
        GITHUB_RELEASES_LATEST_URL,
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    configure_no_window(&mut cmd);

    let guard = match ChildGuard::spawn(cmd) {
        Ok(g) => g,
        Err(e) => return UpdateCheckResult::Error(format!("{e}")),
    };
    let output = match guard.wait_with_output() {
        Ok(o) => o,
        Err(e) => return UpdateCheckResult::Error(format!("{e}")),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return UpdateCheckResult::Error(if stderr.is_empty() {
            "Network error".to_string()
        } else {
            stderr
        });
    }

    let headers = String::from_utf8_lossy(&output.stdout);
    parse_redirect_response(&headers, current_version)
}

pub fn open_url_in_browser(url: &str) {
    #[cfg(windows)]
    {
        use moshy_core::process::configure_no_window;
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "start", "", url]);
        configure_no_window(&mut cmd);
        let _ = cmd.spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = url;
    }
}

pub fn open_folder_in_explorer(dir: &Path) {
    #[cfg(windows)]
    {
        let _ = std::fs::create_dir_all(dir);
        let _ = Command::new("explorer.exe").arg(dir).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
    }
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

    #[test]
    fn test_parse_redirect_response_handles_new_version_current_and_no_tag() {
        let newer = "HTTP/1.1 302 Found\r\nlocation: https://github.com/gLeknya/Moshy/releases/tag/v0.2.4\r\n";
        assert_eq!(
            parse_redirect_response(newer, "0.1.0"),
            UpdateCheckResult::Available {
                latest: "0.2.4".to_string(),
                url: "https://github.com/gLeknya/Moshy/releases/tag/v0.2.4".to_string(),
            }
        );

        let same = "HTTP/2 302\r\nLocation: https://github.com/gLeknya/Moshy/releases/tag/v0.1.0\r\n";
        assert_eq!(
            parse_redirect_response(same, "0.1.0"),
            UpdateCheckResult::UpToDate {
                version: "0.1.0".to_string(),
            }
        );

        let no_releases = "HTTP/1.1 302 Found\r\nLocation: https://github.com/gLeknya/Moshy/releases\r\n";
        assert_eq!(
            parse_redirect_response(no_releases, "0.1.0"),
            UpdateCheckResult::UpToDate {
                version: "0.1.0".to_string(),
            }
        );
    }
}

fn main() {
    slint_build::compile("ui/main.slint").expect("Failed to compile Slint UI");

    #[cfg(target_os = "windows")]
    embed_windows_icon();
}

#[cfg(target_os = "windows")]
fn embed_windows_icon() {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    println!("cargo:rerun-if-changed=assets/moshy.rc");
    println!("cargo:rerun-if-changed=assets/moshy.ico");

    let rc_exe = find_rc_exe();
    let Some(rc_path) = rc_exe else {
        println!("cargo:warning=rc.exe not found; skipping Windows .ico embedding");
        return;
    };

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("moshy.res");

    let status = Command::new(rc_path)
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(Path::new("assets/moshy.rc"))
        .status();

    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
        }
        Ok(s) => {
            println!("cargo:warning=rc.exe exited with {s}; skipping Windows .ico embedding");
        }
        Err(e) => {
            println!("cargo:warning=failed to run rc.exe ({e}); skipping Windows .ico embedding");
        }
    }
}

#[cfg(target_os = "windows")]
fn find_rc_exe() -> Option<std::path::PathBuf> {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = std::fs::read_dir(kits_bin) {
        let mut versions: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        versions.sort();
        versions.reverse();
        for v in versions {
            let candidate = v.join("x64").join("rc.exe");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

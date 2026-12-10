//! Opt-in shell icon location. No working-directory or build-source fallback.
use quotra_shell::ShellOptions;
use std::{io, path::{Path, PathBuf}};

fn icon_path_for_executable(exe: &Path) -> io::Result<PathBuf> {
    if !exe.is_absolute() || exe.file_name().is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "executable path is not an absolute file path"));
    }
    let parent = exe.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "executable has no parent directory"))?;
    Ok(parent.join("assets").join("Quotra.ico"))
}

pub fn icon_path() -> io::Result<PathBuf> {
    icon_path_for_executable(&std::env::current_exe()?)
}

// Match the shell's existing nonfatal tray behavior. A failure to determine the
// executable location disables only the tray; the explicitly opted-in hotkey is
// still attempted. Missing or malformed files are handled by LoadImageW in the
// shell, which reports a failure status/event and retries on TaskbarCreated.
pub fn desktop_shell_options(path: io::Result<PathBuf>) -> ShellOptions {
    match path {
        Ok(path) => ShellOptions::new(path),
        Err(e) => {
            eprintln!("tray disabled: cannot determine executable icon location: {e}");
            let mut options = ShellOptions::window_only();
            options.register_hotkey = true;
            options
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::windows::ffi::OsStrExt, process::Command, sync::atomic::{AtomicU64, Ordering}};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, LoadImageW, IMAGE_ICON, LR_LOADFROMFILE};

    const CHILD: &str = "QUOTRA_WIDGET_RELOCATED_ICON_TEST_CHILD";
    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }
    fn scratch() -> Scratch {
        let root = PathBuf::from(std::env::var_os("TMPDIR").expect("isolated TMPDIR required"))
            .join(format!("quotra-icon-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&root).unwrap();
        Scratch(root)
    }
    // Use the same Windows loading flags as quotra-shell, but never create a
    // message window, register a hotkey, or call Shell_NotifyIconW.
    fn loads_icon(path: &Path) -> bool {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let icon = unsafe { LoadImageW(std::ptr::null_mut(), wide.as_ptr(), IMAGE_ICON, 0, 0, LR_LOADFROMFILE) };
        if icon.is_null() { return false; }
        assert_ne!(unsafe { DestroyIcon(icon) }, 0);
        true
    }

    #[test]
    fn bad_executable_path_and_lookup_error_fail_closed_for_tray_only() {
        assert!(icon_path_for_executable(Path::new("relative.exe")).is_err());
        assert!(icon_path_for_executable(Path::new(r"C:\")).is_err());
        let failed = desktop_shell_options(Err(io::Error::new(io::ErrorKind::NotFound, "synthetic executable lookup failure")));
        assert!(failed.icon_path.is_none());
        assert!(failed.register_hotkey);
        let path = PathBuf::from(r"C:\relocated\assets\Quotra.ico");
        let ok = desktop_shell_options(Ok(path.clone()));
        assert_eq!(ok.icon_path, Some(path));
        assert!(ok.register_hotkey);
        let smoke = ShellOptions::window_only();
        assert!(smoke.icon_path.is_none() && !smoke.register_hotkey);
    }

    #[test]
    fn relocation_probe_child() {
        let Some(expected) = std::env::var_os(CHILD) else { return; };
        let exe = std::env::current_exe().unwrap();
        let icon = icon_path().unwrap();
        assert_eq!(icon, exe.parent().unwrap().join("assets").join("Quotra.ico"));
        assert_ne!(icon, std::env::current_dir().unwrap().join("assets").join("Quotra.ico"));
        match expected.to_str() {
            Some("valid") => assert!(loads_icon(&icon), "staged repository ICO must load"),
            Some("corrupt" | "missing") => assert!(!loads_icon(&icon), "bad ICO must fail"),
            _ => panic!("unknown relocation probe"),
        }
    }

    #[test]
    fn moved_test_executable_uses_neighbor_ico_not_working_directory() {
        let scratch = scratch();
        let before = scratch.0.join("before");
        let after = scratch.0.join("이동된 package");
        let cwd = scratch.0.join("unrelated working directory");
        fs::create_dir_all(before.join("assets")).unwrap();
        fs::create_dir_all(cwd.join("assets")).unwrap();
        fs::write(cwd.join("assets").join("Quotra.ico"), b"decoy").unwrap();

        // This test-only read copies the actual repository asset into scratch.
        // The production executable does not depend on CARGO_MANIFEST_DIR.
        let repository_icon = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../src/Quotra.WinUI/Assets/Quotra.ico");
        fs::copy(&repository_icon, before.join("assets").join("Quotra.ico")).unwrap();
        let test_exe = std::env::current_exe().unwrap();
        let name = test_exe.file_name().unwrap();
        fs::copy(&test_exe, before.join(name)).unwrap();
        fs::rename(&before, &after).unwrap();
        let icon = after.join("assets").join("Quotra.ico");
        for state in ["valid", "corrupt", "missing"] {
            if state == "corrupt" { fs::write(&icon, b"not an icon").unwrap(); }
            if state == "missing" { fs::remove_file(&icon).unwrap(); }
            let result = Command::new(after.join(name)).current_dir(&cwd).env(CHILD, state)
                .args(["--exact", "tray_icon::tests::relocation_probe_child", "--nocapture"])
                .output().unwrap();
            assert!(result.status.success(), "relocated {state} child failed: stdout={} stderr={}",
                String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
            assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"), "probe was not run");
            if state == "valid" { assert_eq!(fs::read(&icon).unwrap(), fs::read(&repository_icon).unwrap()); }
        }
        assert!(!icon.exists());
        assert_eq!(fs::read(cwd.join("assets").join("Quotra.ico")).unwrap(), b"decoy");
    }
}

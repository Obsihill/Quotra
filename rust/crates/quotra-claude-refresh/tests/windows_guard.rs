#![cfg(windows)]
use quotra_claude_refresh::windows_guard::{GuardError, GuardedSnapshot};
use std::{
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};
const ORIGINAL: &str = r#"{"claudeAiOauth":{"accessToken":"synthetic-access","refreshToken":"synthetic-refresh","expiresAt":1000}}"#;
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture {
    dir: PathBuf,
    file: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from(
            std::env::var_os("QUOTRA_TEST_SCRATCH").expect("set isolated QUOTRA_TEST_SCRATCH"),
        );
        assert!(root.is_absolute());
        let dir = root.join(format!(
            "guard-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("synthetic.json");
        fs::write(&file, ORIGINAL).unwrap();
        Self { dir, file }
    }
    fn lock1(&self) -> PathBuf {
        self.dir.join(".oauth_refresh.lock")
    }
    fn lock2(&self) -> PathBuf {
        self.dir.join("synthetic.json.lock")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).unwrap();
    }
}
#[test]
fn locks_and_read_guard_deny_writes_and_release() {
    let f = Fixture::new();
    let mut guard = GuardedSnapshot::acquire(&f.file, Duration::from_secs(1)).unwrap();
    assert!(f.lock1().is_dir());
    assert!(f.lock2().is_dir());
    assert!(guard.prepare().is_ok());
    assert!(guard.recheck().is_ok());
    assert!(fs::write(&f.file, "synthetic-other").is_err());
    assert!(fs::remove_file(&f.file).is_err());
    assert!(!format!("{guard:?}").contains("synthetic"));
    drop(guard);
    assert!(!f.lock1().exists());
    assert!(!f.lock2().exists());
    assert_eq!(fs::read_to_string(&f.file).unwrap(), ORIGINAL);
}
#[test]
fn competing_process_style_lock_and_timeout() {
    let f = Fixture::new();
    let guard = GuardedSnapshot::acquire(&f.file, Duration::from_secs(1)).unwrap();
    let file = f.file.clone();
    let (tx, rx) = mpsc::channel();
    let t = std::thread::spawn(move || {
        tx.send(GuardedSnapshot::acquire(&file, Duration::from_millis(100)).unwrap_err())
            .unwrap();
    });
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(3)).unwrap(),
        GuardError::Busy
    );
    t.join().unwrap();
    assert!(f.lock1().exists());
    assert!(f.lock2().exists());
    drop(guard);
    assert!(GuardedSnapshot::acquire(&f.file, Duration::from_secs(1)).is_ok());
}
#[test]
fn child_process_respects_both_mkdir_locks() {
    const CHILD_FILE: &str = "QUOTRA_SYNTHETIC_GUARD_CHILD_FILE";
    if let Some(path) = std::env::var_os(CHILD_FILE) {
        let file = PathBuf::from(path);
        let root = PathBuf::from(
            std::env::var_os("QUOTRA_TEST_SCRATCH").expect("isolated scratch required"),
        );
        assert!(
            root.is_absolute()
                && file.starts_with(&root)
                && file.file_name().is_some_and(|n| n == "synthetic.json")
        );
        assert_eq!(
            GuardedSnapshot::acquire(&file, Duration::from_millis(100)).unwrap_err(),
            GuardError::Busy
        );
        return;
    }
    let f = Fixture::new();
    let guard = GuardedSnapshot::acquire(&f.file, Duration::from_secs(1)).unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "child_process_respects_both_mkdir_locks",
            "--nocapture",
        ])
        .env(CHILD_FILE, &f.file)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "child failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
    assert!(f.lock1().exists());
    assert!(f.lock2().exists());
    drop(guard);
}
#[test]
fn foreign_legacy_lock_is_preserved_and_partial_acquisition_released() {
    let f = Fixture::new();
    fs::create_dir(f.lock2()).unwrap();
    assert_eq!(
        GuardedSnapshot::acquire(&f.file, Duration::from_millis(30)).unwrap_err(),
        GuardError::Busy
    );
    assert!(!f.lock1().exists());
    assert!(f.lock2().exists());
}
#[test]
fn hardlinks_are_rejected_and_files_untouched() {
    let f = Fixture::new();
    let link = f.dir.join("synthetic-hardlink.json");
    fs::hard_link(&f.file, &link).unwrap();
    assert_eq!(
        GuardedSnapshot::acquire(&f.file, Duration::ZERO).unwrap_err(),
        GuardError::UnsafePath
    );
    assert_eq!(fs::read_to_string(&link).unwrap(), ORIGINAL);
    assert!(!f.lock1().exists());
    assert!(!f.lock2().exists());
}
#[test]
fn symlinks_are_rejected_without_following_them() {
    let f = Fixture::new();
    let link = f.dir.join("synthetic-symlink.json");
    if let Err(error) = std::os::windows::fs::symlink_file(&f.file, &link) {
        if error.raw_os_error() == Some(1314) {
            eprintln!("file-symlink check unavailable: no Windows symlink privilege");
            return;
        }
        panic!("could not create synthetic symlink: {error}");
    }
    assert_eq!(
        GuardedSnapshot::acquire(&link, Duration::ZERO).unwrap_err(),
        GuardError::UnsafePath
    );
    assert_eq!(fs::read_to_string(&f.file).unwrap(), ORIGINAL);
    assert!(!f.lock1().exists());
}
#[test]
fn parent_junction_is_rejected_without_following_it() {
    let f = Fixture::new();
    let junction = f.dir.join("synthetic-junction");
    let target = f.dir.join("synthetic-target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("synthetic.json"), ORIGINAL).unwrap();
    let result = std::process::Command::new("cmd.exe")
        .args(["/c", "mklink", "/J"])
        .arg(junction.to_string_lossy().replace('/', "\\"))
        .arg(target.to_string_lossy().replace('/', "\\"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "could not create synthetic junction: {} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        GuardedSnapshot::acquire(&junction.join("synthetic.json"), Duration::ZERO).unwrap_err(),
        GuardError::UnsafePath
    );
    assert_eq!(
        fs::read_to_string(target.join("synthetic.json")).unwrap(),
        ORIGINAL
    );
    fs::remove_dir(&junction).unwrap();
}
#[test]
fn errors_are_redacted_and_invalid_input_never_changes_file() {
    let f = Fixture::new();
    fs::write(&f.file, "synthetic-secret-invalid").unwrap();
    let mut guard = GuardedSnapshot::acquire(&f.file, Duration::ZERO).unwrap();
    let error = guard.prepare().unwrap_err();
    assert_eq!(error, GuardError::InvalidCredential);
    assert!(!format!("{error:?} {error}").contains("synthetic"));
    drop(guard);
    assert_eq!(
        fs::read_to_string(&f.file).unwrap(),
        "synthetic-secret-invalid"
    );
}

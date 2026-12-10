#![cfg(all(windows, feature = "fixture"))]
use quotra_codex_process::process::{run, Launch, Outcome};
use std::{
    ffi::OsString,
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::var_os("TMPDIR").map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("quotra-codex-process-tests")
            .join(format!(
                "process-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn launch(&self, mode: &str, ready: &Path, late: &Path) -> Launch {
        Launch {
            executable: PathBuf::from(env!("CARGO_BIN_EXE_synthetic-codex-process")),
            args: vec![
                mode.into(),
                ready.as_os_str().into(),
                late.as_os_str().into(),
            ],
            working_directory: self.0.clone(),
            environment: vec![],
        }
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn wait_marker(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(path.exists(), "synthetic child never signalled readiness");
}
#[test]
fn full_path_arguments_environment_and_exit() {
    let s = Scratch::new();
    let copy = s.0.join("한글 space executable.exe");
    fs::copy(env!("CARGO_BIN_EXE_synthetic-codex-process"), &copy).unwrap();
    let marker = s.0.join("result marker");
    let spec = Launch {
        executable: copy,
        args: vec![
            "args".into(),
            marker.as_os_str().into(),
            "space value".into(),
            "quote\"and\\".into(),
            "".into(),
            "한글".into(),
        ],
        working_directory: s.0.clone(),
        environment: vec![("SYNTHETIC_ONLY".into(), "yes".into())],
    };
    assert_eq!(
        run(
            &spec,
            Duration::from_secs(5),
            &AtomicBool::new(false),
            Duration::from_secs(2)
        )
        .unwrap(),
        Outcome::Exited(7)
    );
    assert_eq!(fs::read_to_string(marker).unwrap(), "ok");
}
#[test]
fn cancellation_kills_owned_descendant_but_not_unrelated_fixture() {
    let s = Scratch::new();
    let ready = s.0.join("owned-ready");
    let late = s.0.join("owned-late");
    let outside_ready = s.0.join("outside-ready");
    let outside_late = s.0.join("outside-late");
    let mut outside = Command::new(env!("CARGO_BIN_EXE_synthetic-codex-process"))
        .env_clear()
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .arg("grandchild")
        .arg(&outside_ready)
        .arg(&outside_late)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_marker(&outside_ready);
    let spec = s.launch("tree", &ready, &late);
    let cancel = Arc::new(AtomicBool::new(false));
    let c = cancel.clone();
    let t = thread::spawn(move || run(&spec, Duration::from_secs(8), &c, Duration::from_secs(2)));
    wait_marker(&ready);
    cancel.store(true, Ordering::Release);
    assert_eq!(t.join().unwrap().unwrap(), Outcome::Cancelled);
    assert!(outside.wait().unwrap().success());
    thread::sleep(Duration::from_millis(500));
    assert!(
        outside_late.exists(),
        "unrelated synthetic process must survive"
    );
    assert!(
        !late.exists(),
        "job-contained grandchild survived cancellation"
    );
}
#[test]
fn timeout_kills_contained_descendant() {
    let s = Scratch::new();
    let ready = s.0.join("ready");
    let late = s.0.join("late");
    let spec = s.launch("tree", &ready, &late);
    let start = Instant::now();
    assert_eq!(
        run(
            &spec,
            Duration::from_secs(1),
            &AtomicBool::new(false),
            Duration::from_secs(2)
        )
        .unwrap(),
        Outcome::TimedOut
    );
    assert!(
        ready.exists(),
        "fixture did not start descendant before timeout"
    );
    assert!(start.elapsed() < Duration::from_secs(4));
    thread::sleep(Duration::from_millis(1200));
    assert!(!late.exists());
}
#[test]
fn normal_parent_exit_also_cleans_grandchild() {
    let s = Scratch::new();
    let ready = s.0.join("ready");
    let late = s.0.join("late");
    let spec = s.launch("tree-exit", &ready, &late);
    assert_eq!(
        run(
            &spec,
            Duration::from_secs(5),
            &AtomicBool::new(false),
            Duration::from_secs(2)
        )
        .unwrap(),
        Outcome::Exited(0)
    );
    assert!(ready.exists());
    thread::sleep(Duration::from_millis(2000));
    assert!(!late.exists());
}
#[test]
fn errors_and_prelaunch_cancellation_are_safe() {
    let s = Scratch::new();
    let ready = s.0.join("ready");
    let late = s.0.join("late");
    let mut spec = s.launch("tree", &ready, &late);
    assert_eq!(
        run(
            &spec,
            Duration::from_secs(5),
            &AtomicBool::new(true),
            Duration::from_secs(1)
        )
        .unwrap(),
        Outcome::Cancelled
    );
    assert_eq!(
        run(
            &spec,
            Duration::ZERO,
            &AtomicBool::new(false),
            Duration::from_secs(1)
        )
        .unwrap(),
        Outcome::TimedOut
    );
    assert!(!ready.exists());
    spec.executable = PathBuf::from("relative.exe");
    assert_eq!(
        run(
            &spec,
            Duration::from_secs(1),
            &AtomicBool::new(false),
            Duration::from_secs(1)
        )
        .unwrap_err()
        .kind(),
        std::io::ErrorKind::InvalidInput
    );
    spec.executable = s.0.join("missing.exe");
    assert!(run(
        &spec,
        Duration::from_secs(1),
        &AtomicBool::new(false),
        Duration::from_secs(1)
    )
    .is_err());
    spec.environment = vec![
        (OsString::from("X"), "1".into()),
        (OsString::from("x"), "2".into()),
    ];
    assert_eq!(
        run(
            &spec,
            Duration::from_secs(1),
            &AtomicBool::new(false),
            Duration::from_secs(1)
        )
        .unwrap_err()
        .kind(),
        std::io::ErrorKind::InvalidInput
    );
    assert!(!ready.exists());
}

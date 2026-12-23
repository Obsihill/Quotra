//! Isolated auth files and in-memory HTTP only; no process environment mutation.
use super::*;
use crate::codex_bound::BoundCodex;
use quotra_providers::{http::{Request, Response, Transport}, ProviderError};
use quotra_runtime::Event;
use std::{fs, path::Path, sync::{atomic::{AtomicUsize, Ordering}, mpsc}, time::Duration};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture { root: PathBuf, path: Arc<Mutex<PathBuf>> }
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("quotra-codex-bound-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("auth.json");
        Self { root, path: Arc::new(Mutex::new(path)) }
    }
    fn write(&self, key: &str) { write_auth(&self.path.lock().unwrap(), key); }
    fn source(&self, http: SharedTransport) -> Arc<BoundCodex> {
        let path = self.path.clone();
        Arc::new(BoundCodex::with_path(http, Arc::new(move || Ok(path.lock().unwrap().clone()))))
    }
}
impl Drop for Fixture { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); } }
fn write_auth(path: &Path, key: &str) {
    fs::write(path, format!(r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"synthetic-{key}","account_id":"account-{key}"}}}}"#)).unwrap();
}
struct Http {
    calls: AtomicUsize,
    status: AtomicUsize,
    gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}
impl Http { fn new() -> Self { Self { calls: AtomicUsize::new(0), status: AtomicUsize::new(200), gate: Mutex::new(None) } } }
impl Transport for Http {
    fn get(&self, req: Request<'_>) -> Result<Response, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(matches!(req.bearer, "synthetic-a" | "synthetic-b"));
        assert_eq!(req.account_id, Some(if req.bearer == "synthetic-a" { "account-a" } else { "account-b" }));
        assert!(req.url.starts_with("https://chatgpt.com/"));
        assert!(!req.url.contains(req.bearer));
        if let Some((entered, release)) = self.gate.lock().unwrap().take() {
            entered.send(()).unwrap(); release.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        let used = if req.bearer == "synthetic-a" { 10 } else { 40 };
        Ok(Response { status: self.status.load(Ordering::SeqCst) as u16, body: format!(r#"{{"private":"synthetic-secret","rate_limit":{{"primary_window":{{"used_percent":{used},"limit_window_seconds":604800,"resets_in_seconds":3600}}}}}}"#) })
    }
}
fn coordinator(source: Arc<BoundCodex>) -> Coordinator {
    let entry = catalog().unwrap().into_iter().find(|e| e.id == "codex").unwrap();
    Coordinator::new_without_sampling(vec![entry], vec![("codex".into(), sanitized(source))], Arc::new(SystemClock::default())).unwrap()
}
fn refresh(c: &Coordinator, rx: &mpsc::Receiver<Event>) {
    c.request_refresh().unwrap(); c.tick();
    match rx.recv_timeout(Duration::from_secs(5)).unwrap() { Event::StateChanged(_) => (), _ => panic!("sampling disabled") }
}
fn row(c: &Coordinator, source: &BoundCodex) -> Row { live_rows(c, source).remove(0) }
fn approx(actual: Option<f64>, expected: f64) { assert!((actual.unwrap() - expected).abs() < 1e-9); }

#[test]
fn file_switch_is_hidden_on_next_snapshot_without_waiting_for_provider_poll() {
    let f = Fixture::new(); f.write("a");
    let http = Arc::new(Http::new());
    let source = f.source(http.clone()); let mut c = coordinator(source.clone()); let rx = c.subscribe();
    refresh(&c, &rx);
    let mut prior = project(&c.state().providers[0]);
    prior.primary = Some(0.91);
    let observation = &c.state().providers[0];
    let earlier = observation.updated_at.unwrap() - chrono::Duration::seconds(60);
    assert_eq!(source.forecast(&observation.note, &prior, earlier), Forecast::Collecting);
    let first = row(&c, &source); approx(first.primary, 0.9);
    assert!(matches!(first.forecast, Forecast::Estimate { rate, .. } if (rate - 60.).abs() < 0.001));
    assert!(!format!("{first:?}").contains("synthetic"));
    assert!(c.state().providers[0].history_key.is_none() && c.state().last_sample_at.is_none());
    f.write("b");
    let calls = http.calls.load(Ordering::SeqCst);
    let changed = row(&c, &source);
    assert_eq!(changed.primary, None); assert_eq!(changed.primary_reset, None);
    assert_eq!(changed.status, "계정 변경 · 다시 조회");
    assert_eq!(http.calls.load(Ordering::SeqCst), calls);
    // clear_values emitted one state change and queued a new request.
    rx.recv_timeout(Duration::from_secs(5)).unwrap(); c.tick(); rx.recv_timeout(Duration::from_secs(5)).unwrap();
    approx(row(&c, &source).primary, 0.6);
    assert_eq!(row(&c, &source).forecast, Forecast::Collecting);
    c.shutdown();
}

#[test]
fn midflight_switch_rejects_success_and_failure_and_can_recover() {
    for status in [200, 503] {
        let f = Fixture::new(); f.write("a");
        let http = Arc::new(Http::new());
        let source = f.source(http.clone()); let mut c = coordinator(source.clone()); let rx = c.subscribe();
        refresh(&c, &rx); approx(row(&c, &source).primary, 0.9);
        let (entered_tx, entered_rx) = mpsc::channel(); let (release_tx, release_rx) = mpsc::channel();
        *http.gate.lock().unwrap() = Some((entered_tx, release_rx));
        http.status.store(status, Ordering::SeqCst);
        c.request_refresh().unwrap(); c.tick(); entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        f.write("b"); release_tx.send(()).unwrap(); rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let changed = row(&c, &source); assert_eq!(changed.primary, None);
        assert_eq!(changed.status, "계정 변경 · 다시 조회");
        http.status.store(200, Ordering::SeqCst);
        refresh(&c, &rx); approx(row(&c, &source).primary, 0.6);
        c.shutdown();
    }
}

#[test]
fn observed_aba_during_fetch_invalidates_even_when_final_file_matches() {
    let f = Fixture::new(); f.write("a");
    let http = Arc::new(Http::new()); let source = f.source(http.clone());
    let mut c = coordinator(source.clone()); let rx = c.subscribe();
    refresh(&c, &rx); approx(row(&c, &source).primary, 0.9);
    let (entered_tx, entered_rx) = mpsc::channel(); let (release_tx, release_rx) = mpsc::channel();
    *http.gate.lock().unwrap() = Some((entered_tx, release_rx));
    c.request_refresh().unwrap(); c.tick(); entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    f.write("b"); assert!(row(&c, &source).primary.is_none());
    rx.recv_timeout(Duration::from_secs(5)).unwrap(); // clear event
    f.write("a"); release_tx.send(()).unwrap();
    // Tick until the pending retry completes. Any earlier stale completion
    // event is checked too, so the assertion cannot run before the worker ends.
    let mut completed = false;
    for _ in 0..250 {
        c.tick();
        if let Ok(Event::StateChanged(view)) = rx.recv_timeout(Duration::from_millis(20)) {
            assert!(project(&view.providers[0]).primary.is_none());
            completed = true;
            break;
        }
    }
    assert!(completed, "pending retry did not complete");
    assert!(row(&c, &source).primary.is_none());
    c.shutdown();
}

#[test]
fn missing_malformed_and_unbound_credentials_fail_closed_without_http() {
    let f = Fixture::new(); let http = Arc::new(Http::new()); let source = f.source(http.clone());
    let mut c = coordinator(source.clone()); let rx = c.subscribe();
    for text in [None, Some("bad"), Some(r#"{"tokens":{"access_token":"synthetic-a"}}"#), Some(r#"{"tokens":{"access_token":"synthetic-a","account_id":""}}"#), Some(r#"{"tokens":{"account_id":"account-a"}}"#), Some(r#"{"auth_mode":"apikey","tokens":{"access_token":"synthetic-a","account_id":"account-a"}}"#)] {
        if let Some(text) = text { fs::write(&*f.path.lock().unwrap(), text).unwrap(); }
        else { let _ = fs::remove_file(&*f.path.lock().unwrap()); }
        refresh(&c, &rx); assert!(row(&c, &source).primary.is_none());
        assert_eq!(http.calls.load(Ordering::SeqCst), 0);
    }
    f.write("a"); refresh(&c, &rx); approx(row(&c, &source).primary, 0.9);
    fs::write(&*f.path.lock().unwrap(), "bad").unwrap();
    assert!(row(&c, &source).primary.is_none());
    c.shutdown();
}

#[test]
fn change_of_path_or_failure_does_not_retain_previous_quota() {
    let f = Fixture::new(); f.write("a"); let http = Arc::new(Http::new());
    let source = f.source(http.clone()); let mut c = coordinator(source.clone()); let rx = c.subscribe();
    refresh(&c, &rx); approx(row(&c, &source).primary, 0.9);
    http.status.store(503, Ordering::SeqCst); refresh(&c, &rx);
    assert!(row(&c, &source).primary.is_none());
    assert_eq!(row(&c, &source).status, "조회 오류");
    http.status.store(200, Ordering::SeqCst); refresh(&c, &rx);
    let other = f.root.join("other.json"); write_auth(&other, "a"); *f.path.lock().unwrap() = other;
    assert!(row(&c, &source).primary.is_none());
    c.shutdown();
}

#[test]
fn old_coordinator_copy_never_matches_new_completion_marker() {
    let f = Fixture::new(); f.write("a"); let http = Arc::new(Http::new());
    let source = f.source(http); let mut c = coordinator(source.clone()); let rx = c.subscribe();
    refresh(&c, &rx);
    let old = c.state().providers.remove(0);
    assert!(source.visibility(&old.note) == codex_bound::Visibility::Valid);
    refresh(&c, &rx);
    assert!(source.visibility(&old.note) == codex_bound::Visibility::Waiting);
    approx(row(&c, &source).primary, 0.9);
    c.shutdown();
}

#[test]
#[cfg(not(windows))]
fn system_discovery_uses_isolated_home_and_codex_home() {
    const CHILD: &str = "QUOTRA_FAKE_DISCOVERY_CHILD";
    if let Ok(expected) = std::env::var(CHILD) {
        let http = Arc::new(Http::new());
        let source = Arc::new(BoundCodex::system(http));
        let mut c = coordinator(source.clone()); let rx = c.subscribe();
        refresh(&c, &rx);
        approx(row(&c, &source).primary, if expected == "custom" { 0.6 } else { 0.9 });
        c.shutdown();
        return;
    }
    let f = Fixture::new();
    let home = f.root.join("home"); let default_dir = home.join(".codex"); let custom = f.root.join("custom");
    fs::create_dir_all(&default_dir).unwrap(); fs::create_dir_all(&custom).unwrap();
    write_auth(&default_dir.join("auth.json"), "a"); write_auth(&custom.join("auth.json"), "b");
    for mode in ["default", "custom"] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.arg("--exact").arg("codex_tests::system_discovery_uses_isolated_home_and_codex_home")
            .arg("--test-threads=1").env_clear().env("HOME", &home).env("TMPDIR", &f.root).env(CHILD, mode);
        if mode == "custom" { child.env("CODEX_HOME", &custom); }
        let output = child.output().unwrap();
        assert!(output.status.success(), "isolated discovery subprocess failed: {}", String::from_utf8_lossy(&output.stderr));
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"), "discovery test did not run");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn nonunicode_codex_home_never_opens_default_or_sends_http() {
    use std::{ffi::{CString, OsString}, io::{self, Read}, os::{fd::FromRawFd, unix::ffi::{OsStrExt, OsStringExt}}};
    const CHILD: &str = "QUOTRA_CODEX_NONUNICODE_CHILD";
    if let Ok(mode) = std::env::var(CHILD) {
        assert_eq!(std::env::var_os("HOME"), Some(std::env::temp_dir().join("home").into_os_string()), "child HOME must be isolated");
        assert!(matches!(mode.as_str(), "nonunicode" | "absent"));
        let http = Arc::new(Http::new());
        let source = Arc::new(BoundCodex::system(http.clone()));
        let mut c = coordinator(source.clone()); let rx = c.subscribe();
        refresh(&c, &rx);
        let result = row(&c, &source);
        if mode == "nonunicode" {
            assert_eq!(quotra_providers::codex::auth_path().unwrap_err().to_string(), "CODEX_HOME is not valid Unicode");
            assert_eq!(result.primary, None);
            assert_eq!(result.status, "자격 증명 조회 오류");
            assert_eq!(http.calls.load(Ordering::SeqCst), 0);
        } else {
            approx(result.primary, 0.9);
            assert_eq!(http.calls.load(Ordering::SeqCst), 1);
        }
        c.shutdown();
        return;
    }
    let f = Fixture::new();
    let home = f.root.join("home"); let default = home.join(".codex");
    fs::create_dir_all(&default).unwrap();
    let trap = default.join("auth.json"); write_auth(&trap, "a");
    let mut invalid = f.root.as_os_str().as_bytes().to_vec();
    invalid.extend_from_slice(b"/private-invalid-\xff");
    let invalid = OsString::from_vec(invalid);
    for mode in ["nonunicode", "absent"] {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        assert!(fd >= 0, "inotify_init1: {}", io::Error::last_os_error());
        let mut watch = unsafe { fs::File::from_raw_fd(fd) };
        let path = CString::new(trap.as_os_str().as_bytes()).unwrap();
        assert!(unsafe { libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_OPEN) } >= 0, "inotify_add_watch: {}", io::Error::last_os_error());
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "codex_tests::nonunicode_codex_home_never_opens_default_or_sends_http", "--test-threads=1"])
            .env_clear().env("HOME", &home).env("TMPDIR", &f.root).env(CHILD, mode);
        if mode == "nonunicode" { child.env("CODEX_HOME", &invalid); }
        let output = child.output().unwrap();
        assert!(output.status.success(), "{mode}: {} {}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"), "{mode}: child test did not run");
        let mut events = [0u8; 4096];
        let opened = match watch.read(&mut events) {
            Ok(n) => n > 0,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
            Err(e) => panic!("inotify read: {e}"),
        };
        assert_eq!(opened, mode == "absent", "{mode}: unexpected default auth open");
    }
}

#[test]
fn manual_backend_refresh_invalidates_values_before_work_is_started() {
    let f = Fixture::new(); f.write("a"); let http = Arc::new(Http::new());
    let source = f.source(http.clone()); let c = coordinator(source.clone()); let rx = c.subscribe();
    refresh(&c, &rx);
    let mut backend = Backend { engine: Engine::Live { coordinator: c, codex: source }, credit: credit::Credit::demo() };
    approx(backend.snapshot()[0].primary, 0.9);
    let before = http.calls.load(Ordering::SeqCst);
    backend.refresh();
    assert_eq!(backend.snapshot()[0].primary, None);
    assert_eq!(http.calls.load(Ordering::SeqCst), before);
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let Engine::Live { coordinator, .. } = &backend.engine else { unreachable!() };
    coordinator.tick(); rx.recv_timeout(Duration::from_secs(5)).unwrap();
    approx(backend.snapshot()[0].primary, 0.9);
    backend.shutdown();
}

#[test]
fn oversized_and_non_regular_auth_are_rejected() {
    let f = Fixture::new(); let http = Arc::new(Http::new());
    let source = f.source(http.clone()); let mut c = coordinator(source.clone()); let rx = c.subscribe();
    fs::write(&*f.path.lock().unwrap(), vec![b'x'; 65537]).unwrap();
    refresh(&c, &rx); assert!(row(&c, &source).primary.is_none());
    *f.path.lock().unwrap() = f.root.clone();
    refresh(&c, &rx); assert!(row(&c, &source).primary.is_none());
    assert_eq!(http.calls.load(Ordering::SeqCst), 0);
    c.shutdown();
}

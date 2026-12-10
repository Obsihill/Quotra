use chrono::Utc;
use quotra_app_core::CatalogEntry;
use quotra_core::UsageHistory;
use quotra_provider_sources::{CodexAuth, CodexBackend, DefaultCodexBackend, ProviderSource};
use quotra_providers::{
    auth::{CredentialStore, COMMAND_CODE_RESOURCE, OPENCODE_RESOURCE},
    codex::{self, FetchResult, FetchStatus},
    http::{Request, Response, Transport},
    ProviderError,
};
use quotra_runtime::{Coordinator, Event, StateView, SystemClock, UsageSource};
use std::{
    collections::VecDeque,
    fs,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const SECRET: &str = "synthetic-super-secret";
const LEAK: &str = "synthetic-secret-from-injected-store";
#[derive(Default)]
struct Store {
    key: Mutex<Option<String>>,
    fail: Mutex<bool>,
    loads: Mutex<Vec<String>>,
    writes: AtomicUsize,
}
impl Store {
    fn key(&self, key: Option<&str>) {
        *self.key.lock().unwrap() = key.map(str::to_owned);
    }
}
impl CredentialStore for Store {
    fn load(&self, resource: &str) -> Result<Option<String>, ProviderError> {
        self.loads.lock().unwrap().push(resource.into());
        if *self.fail.lock().unwrap() {
            Err(ProviderError(LEAK.into()))
        } else {
            Ok(self.key.lock().unwrap().clone())
        }
    }
    fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        panic!("save forbidden");
    }
    fn delete(&self, _: &str) -> Result<(), ProviderError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        panic!("delete forbidden");
    }
}
#[derive(Default)]
struct FakeHttp {
    replies: Mutex<VecDeque<Result<Response, ProviderError>>>,
    requests: Mutex<Vec<(String, String, Duration)>>,
}
impl FakeHttp {
    fn add(&self, status: u16, body: &str) {
        self.replies.lock().unwrap().push_back(Ok(Response {
            status,
            body: body.into(),
        }));
    }
}
impl Transport for FakeHttp {
    fn get(&self, r: Request<'_>) -> Result<Response, ProviderError> {
        self.requests
            .lock()
            .unwrap()
            .push((r.url.into(), r.bearer.into(), r.timeout));
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected HTTP")
    }
}
fn coordinator(id: &str, source: ProviderSource) -> Coordinator {
    Coordinator::new(
        vec![CatalogEntry {
            id: id.into(),
            ..Default::default()
        }],
        vec![(id.into(), Arc::new(source) as Arc<dyn UsageSource>)],
        Arc::new(UsageHistory::new()),
        Arc::new(SystemClock::default()),
    )
    .unwrap()
}
fn wait(rx: &mpsc::Receiver<Event>, predicate: impl Fn(&StateView) -> bool) -> StateView {
    let end = Instant::now() + Duration::from_secs(4);
    loop {
        match rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .expect("event timeout")
        {
            Event::StateChanged(v) if predicate(&v) => return v,
            _ => {}
        }
    }
}
fn fetch(
    c: &Coordinator,
    rx: &mpsc::Receiver<Event>,
    predicate: impl Fn(&StateView) -> bool,
) -> StateView {
    c.request_refresh().unwrap();
    c.tick();
    wait(rx, predicate)
}

#[test]
fn command_code_success_failures_missing_key_and_credential_error() {
    let http = Arc::new(FakeHttp::default());
    let store = Arc::new(Store::default());
    store.key(Some(SECRET));
    http.add(200, r#"{"data":{"org":{"id":"org/a"}}}"#);
    http.add(
        200,
        r#"{"credits":{"monthlyCredits":60},"windowLimits":{"fiveHour":{"used":2,"cap":10}}}"#,
    );
    http.add(200, r#"{"planId":"individual-pro-v1","status":"active"}"#);
    let source = ProviderSource::command_code(http.clone(), store.clone());
    let mut c = coordinator("commandcode", source);
    let rx = c.subscribe();
    c.tick();
    let v = wait(&rx, |v| v.providers[0].primary.is_some());
    assert_eq!(v.providers[0].primary.as_ref().unwrap().used, 0.25);
    assert_eq!(v.providers[0].secondary.as_ref().unwrap().used, 0.2);
    assert_eq!(v.providers[0].primary_label, "월간");
    assert_eq!(v.providers[0].plan, "Pro");
    assert!(v.providers[0]
        .history_key
        .as_ref()
        .unwrap()
        .starts_with("commandcode-monthly-"));
    let req = http.requests.lock().unwrap();
    assert_eq!(req.len(), 3);
    assert!(req[1].0.ends_with("?orgId=org%2Fa"));
    assert!(req
        .iter()
        .all(|r| r.1 == SECRET && r.2 <= Duration::from_secs(10)));
    drop(req);
    http.add(401, SECRET);
    let v = fetch(&c, &rx, |v| v.providers[0].error.is_some());
    assert_eq!(v.providers[0].primary.as_ref().unwrap().used, 0.25);
    assert!(!v.providers[0].error.as_ref().unwrap().contains(SECRET));
    *store.fail.lock().unwrap() = true;
    let v = fetch(&c, &rx, |v| {
        !v.providers[0].linked && v.providers[0].note == "Command Code credential unavailable"
    });
    assert!(!format!("{:?}", v).contains(LEAK));
    assert!(v.providers[0].primary.is_none());
    *store.fail.lock().unwrap() = false;
    store.key(None);
    let v = fetch(&c, &rx, |v| {
        v.providers[0].error.is_none() && v.providers[0].primary.is_none()
    });
    assert!(!v.providers[0].linked);
    assert!(v.providers[0].updated_at.is_none());
    assert!(store
        .loads
        .lock()
        .unwrap()
        .iter()
        .all(|s| s == COMMAND_CODE_RESOURCE));
    assert_eq!(store.writes.load(Ordering::SeqCst), 0);
    c.shutdown();
}

#[test]
fn opencode_key_missing_schema_auth_and_success() {
    let http = Arc::new(FakeHttp::default());
    let store = Arc::new(Store::default());
    let mut c = coordinator(
        "opencode-go",
        ProviderSource::opencode_go(http.clone(), store.clone()),
    );
    let rx = c.subscribe();
    c.tick();
    let v = wait(&rx, |v| v.providers[0].updated_at.is_some());
    assert!(v.providers[0].linked && v.providers[0].primary.is_none());
    assert!(http.requests.lock().unwrap().is_empty());
    store.key(Some(" synthetic-super-secret "));
    http.add(
        200,
        r#"{"usage":{"monthly":{"percent":35,"resetsAt":1800000000}}}"#,
    );
    let v = fetch(&c, &rx, |v| v.providers[0].primary.is_some());
    assert_eq!(v.providers[0].primary.as_ref().unwrap().used, 0.35);
    assert_eq!(
        v.providers[0].history_key.as_deref(),
        Some("opencode-go-monthly")
    );
    let req = http.requests.lock().unwrap();
    assert_eq!(req[0].0, quotra_providers::opencode::USAGE_URL);
    assert_eq!(req[0].1, SECRET);
    assert!(req[0].2 <= Duration::from_secs(8));
    drop(req);
    http.add(200, SECRET);
    let v = fetch(&c, &rx, |v| v.providers[0].error.is_some());
    assert_eq!(v.providers[0].primary.as_ref().unwrap().used, 0.35);
    assert!(!v.providers[0].error.as_ref().unwrap().contains(SECRET));
    http.add(403, SECRET);
    let v = fetch(&c, &rx, |v| {
        v.providers[0]
            .error
            .as_ref()
            .is_some_and(|e| e.contains("API 키"))
    });
    assert_eq!(v.providers[0].primary.as_ref().unwrap().used, 0.35);
    assert!(store
        .loads
        .lock()
        .unwrap()
        .iter()
        .all(|s| s == OPENCODE_RESOURCE));
    assert_eq!(store.writes.load(Ordering::SeqCst), 0);
    c.shutdown();
}

struct FakeCodex {
    result: Mutex<Option<FetchResult>>,
    calls: AtomicUsize,
}
impl CodexBackend for FakeCodex {
    fn fetch(
        &self,
        _: &dyn Transport,
        _: &str,
        _: &CodexAuth,
        _: chrono::DateTime<Utc>,
    ) -> FetchResult {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.result.lock().unwrap().take().unwrap()
    }
}
#[test]
fn codex_status_mapping_redacts_details_and_raw_data() {
    for status in [
        FetchStatus::NoCredential,
        FetchStatus::Expired,
        FetchStatus::RateLimited,
        FetchStatus::NetworkError,
        FetchStatus::SchemaChanged,
        FetchStatus::Ok,
    ] {
        let backend = Arc::new(FakeCodex {
            result: Mutex::new(Some(FetchResult {
                status,
                usage: None,
                detail: SECRET.into(),
                endpoint: SECRET.into(),
                raw_json: Some(SECRET.into()),
            })),
            calls: AtomicUsize::new(0),
        });
        let source = ProviderSource::codex_with_backend(
            Arc::new(FakeHttp::default()),
            codex::DEFAULT_HOST,
            CodexAuth::Discover,
            backend.clone(),
        );
        let mut c = coordinator("codex", source);
        let rx = c.subscribe();
        c.tick();
        let v = wait(&rx, |v| v.providers[0].error.is_some());
        assert!(v.providers[0].linked);
        assert!(!format!("{:?}", v).contains(SECRET));
        assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
        c.shutdown();
    }
}
#[test]
fn codex_http_real_adapter_synthetic_auth_and_fallback() {
    let dir = PathForTest::new();
    let path = dir.0.join("auth.json");
    fs::write(
        &path,
        format!(r#"{{"tokens":{{"access_token":"{SECRET}","account_id":"synthetic-account"}}}}"#),
    )
    .unwrap();
    let http = Arc::new(FakeHttp::default());
    http.add(403, SECRET);
    http.add(
        200,
        r#"{"plan_type":"plus","used_percent":20,"window_minutes":300,"reset_after_seconds":120}"#,
    );
    let source = ProviderSource::codex(http.clone(), CodexAuth::AuthFile(path));
    let mut c = coordinator("codex", source);
    let rx = c.subscribe();
    c.tick();
    let v = wait(&rx, |v| v.providers[0].primary.is_some());
    let p = &v.providers[0];
    assert_eq!(p.primary.as_ref().unwrap().used, 0.2);
    assert_eq!(p.history_key.as_deref(), Some("codex-session"));
    assert_eq!(p.primary_label, "세션");
    assert_eq!(p.plan, "Plus");
    assert_eq!(http.requests.lock().unwrap().len(), 2);
    assert!(!format!("{:?}", v).contains(SECRET));
    c.shutdown();
}
#[cfg(feature = "fixture")]
struct SyntheticAppServer(std::path::PathBuf);
#[cfg(feature = "fixture")]
impl CodexBackend for SyntheticAppServer {
    fn fetch(
        &self,
        _: &dyn Transport,
        _: &str,
        _: &CodexAuth,
        now: chrono::DateTime<Utc>,
    ) -> FetchResult {
        codex::fetch_app_server(
            std::path::Path::new(env!("CARGO_BIN_EXE_synthetic-codex-server")),
            &self.0,
            now,
        )
    }
}
#[cfg(feature = "fixture")]
#[test]
fn codex_synthetic_child_rpc_integrates_with_coordinator() {
    let home = PathForTest::new();
    let http = Arc::new(FakeHttp::default());
    let source = ProviderSource::codex_with_backend(
        http.clone(),
        codex::DEFAULT_HOST,
        CodexAuth::Discover,
        Arc::new(SyntheticAppServer(home.0.clone())),
    );
    let mut c = coordinator("codex", source);
    let rx = c.subscribe();
    c.tick();
    let v = wait(&rx, |v| v.providers[0].primary.is_some());
    let p = &v.providers[0];
    assert_eq!(p.primary.as_ref().unwrap().used, 0.2);
    assert_eq!(p.secondary.as_ref().unwrap().used, 0.01);
    assert_eq!(p.history_key.as_deref(), Some("codex"));
    assert_eq!(p.plan, "Plus");
    assert!(http.requests.lock().unwrap().is_empty());
    c.shutdown();
}

struct PathForTest(std::path::PathBuf);
impl PathForTest {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "synthetic-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for PathForTest {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct DelayedHttp {
    started: mpsc::Sender<Duration>,
    release: Mutex<mpsc::Receiver<()>>,
    calls: AtomicUsize,
}
impl Transport for DelayedHttp {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.send(request.timeout).unwrap();
        self.release.lock().unwrap().recv().unwrap();
        Ok(Response {
            status: 200,
            body: r#"{"data":{"org":{"id":"synthetic-org"}}}"#.into(),
        })
    }
}

#[test]
fn timed_out_http_cannot_start_a_followup_and_timeout_is_capped() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let http = Arc::new(DelayedHttp {
        started: started_tx,
        release: Mutex::new(release_rx),
        calls: AtomicUsize::new(0),
    });
    let store = Arc::new(Store::default());
    store.key(Some(SECRET));
    let source = ProviderSource::command_code(http.clone(), store.clone())
        .with_timeout(Duration::from_millis(100))
        .unwrap();
    let mut c = coordinator("commandcode", source);
    let rx = c.subscribe();
    c.tick();
    let timeout = started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(timeout > Duration::ZERO && timeout <= Duration::from_millis(100));
    wait(&rx, |v| !v.providers[0].linked && v.providers[0].note == "Command Code fetch timed out");
    // Any successful retry after release must be an empty fetch, so the first
    // worker has completed and had an opportunity to attempt a follow-up.
    store.key(None);
    release_tx.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        c.request_refresh().unwrap();
        c.tick();
        if let Ok(Event::StateChanged(v)) = rx.recv_timeout(Duration::from_millis(50)) {
            if !v.providers[0].linked && v.providers[0].note == "Command Code API key not connected" {
                break;
            }
        }
        assert!(
            Instant::now() < end,
            "fetch did not recover after blocked HTTP returned"
        );
    }
    assert_eq!(http.calls.load(Ordering::SeqCst), 1);
    c.shutdown();
}

struct Blocked {
    started: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
    calls: AtomicUsize,
}
impl CredentialStore for Blocked {
    fn load(&self, _: &str) -> Result<Option<String>, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.send(()).unwrap();
        self.release.lock().unwrap().recv().unwrap();
        Ok(None)
    }
    fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> {
        unreachable!()
    }
    fn delete(&self, _: &str) -> Result<(), ProviderError> {
        unreachable!()
    }
}
#[test]
fn timeout_rejects_overlap_and_late_results_then_recovers() {
    let (stx, srx) = mpsc::channel();
    let (rtx, rrx) = mpsc::channel();
    let store = Arc::new(Blocked {
        started: stx,
        release: Mutex::new(rrx),
        calls: AtomicUsize::new(0),
    });
    let source = ProviderSource::opencode_go(Arc::new(FakeHttp::default()), store.clone())
        .with_timeout(Duration::from_millis(100))
        .unwrap();
    let mut c = coordinator("opencode-go", source);
    let rx = c.subscribe();
    c.tick();
    srx.recv_timeout(Duration::from_secs(2)).unwrap();
    let v = wait(&rx, |v| {
        v.providers[0].error.as_deref() == Some("provider fetch timed out")
    });
    assert!(v.providers[0].primary.is_none());
    let v = fetch(&c, &rx, |v| {
        v.providers[0].error.as_deref() == Some("previous provider fetch is still running")
    });
    assert!(v.providers[0].updated_at.is_none());
    assert_eq!(store.calls.load(Ordering::SeqCst), 1);
    rtx.send(()).unwrap();
    thread::sleep(Duration::from_millis(50));
    assert!(c.state().providers[0].updated_at.is_none());
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        c.request_refresh().unwrap();
        c.tick();
        if srx.recv_timeout(Duration::from_millis(20)).is_ok() {
            break;
        }
        assert!(
            Instant::now() < end,
            "blocked worker did not release its gate"
        );
    }
    rtx.send(()).unwrap();
    let v = wait(&rx, |v| v.providers[0].updated_at.is_some());
    assert!(v.providers[0].error.is_none());
    c.shutdown();
}
#[test]
fn cancellation_returns_promptly_and_does_not_start_later_http() {
    let (stx, srx) = mpsc::channel();
    let (rtx, rrx) = mpsc::channel();
    let store = Arc::new(Blocked {
        started: stx,
        release: Mutex::new(rrx),
        calls: AtomicUsize::new(0),
    });
    let http = Arc::new(FakeHttp::default());
    let mut c = coordinator(
        "opencode-go",
        ProviderSource::opencode_go(http.clone(), store),
    );
    c.tick();
    srx.recv_timeout(Duration::from_secs(2)).unwrap();
    let start = Instant::now();
    c.shutdown();
    assert!(start.elapsed() < Duration::from_secs(1));
    rtx.send(()).unwrap();
    thread::sleep(Duration::from_millis(50));
    assert!(http.requests.lock().unwrap().is_empty());
}
#[test]
fn invalid_timeout_and_remote_diagnostic_hosts_are_rejected_without_side_effects() {
    let http = Arc::new(FakeHttp::default());
    let store = Arc::new(Store::default());
    assert!(ProviderSource::opencode_go(http.clone(), store.clone())
        .with_timeout(Duration::ZERO)
        .is_err());
    assert!(ProviderSource::opencode_go(http.clone(), store.clone())
        .with_timeout(Duration::from_secs(121))
        .is_err());
    let fake = Arc::new(FakeCodex {
        result: Mutex::new(None),
        calls: AtomicUsize::new(0),
    });
    let mut c = coordinator(
        "codex",
        ProviderSource::codex_with_backend(
            http.clone(),
            "https://evil.test",
            CodexAuth::Discover,
            fake.clone(),
        ),
    );
    let rx = c.subscribe();
    c.tick();
    wait(&rx, |v| v.providers[0].error.is_some());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    c.shutdown();
    store.key(Some(SECRET));
    let mut c = coordinator(
        "commandcode",
        ProviderSource::command_code_with_base(http.clone(), store, "https://evil.test"),
    );
    let rx = c.subscribe();
    c.tick();
    wait(&rx, |v| v.providers[0].error.is_some());
    assert!(http.requests.lock().unwrap().is_empty());
    c.shutdown();
    let _ = DefaultCodexBackend;
}

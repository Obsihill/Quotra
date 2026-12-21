//! Offline end-to-end composition: real provider parsers/sources and coordinator,
//! with only synthetic stores, injected transports and fake Codex backend.
use super::*;
use quotra_provider_sources::{CodexAuth, CodexBackend, ProviderSource};
use quotra_providers::{auth::CredentialStore, codex, http::{Request, Response, Transport}, ProviderError};
use quotra_runtime::{Event, StateView};
use std::sync::{atomic::{AtomicUsize, Ordering}, mpsc};
use std::time::Duration;

#[derive(Clone)]
enum Key { Value(&'static str), Missing, Unavailable }
struct Store(Mutex<Key>);
impl CredentialStore for Store {
    fn load(&self, _: &str) -> Result<Option<String>, ProviderError> {
        match &*self.0.lock().unwrap() {
            Key::Value(key) => Ok(Some((*key).into())),
            Key::Missing => Ok(None),
            Key::Unavailable => Err(ProviderError("private diagnostic".into())),
        }
    }
    fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> { panic!("read-only") }
    fn delete(&self, _: &str) -> Result<(), ProviderError> { panic!("read-only") }
}
struct Http { calls: AtomicUsize, status: AtomicUsize, store: Arc<Store>, switch_during: AtomicUsize }
impl Transport for Http {
    fn get(&self, req: Request<'_>) -> Result<Response, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(matches!(req.bearer, "synthetic-a" | "synthetic-b"));
        assert!(!req.url.contains(req.bearer));
        match self.switch_during.swap(0, Ordering::SeqCst) {
            1 => *self.store.0.lock().unwrap() = Key::Value("synthetic-b"),
            2 => *self.store.0.lock().unwrap() = Key::Missing,
            3 => *self.store.0.lock().unwrap() = Key::Unavailable,
            _ => (),
        }
        let body = if req.url == quotra_providers::opencode::USAGE_URL {
            r#"{"usage":{"monthly":{"percent":35,"resetsAt":1900000000}}}"#
        } else if req.url.ends_with("/alpha/whoami?limits=1") {
            r#"{"data":{"org":{"id":"org/a"}}}"#
        } else if req.url.contains("/alpha/billing/credits?orgId=org%2Fa") {
            r#"{"credits":{"monthlyCredits":60},"windowLimits":{"fiveHour":{"used":2,"cap":10}}}"#
        } else if req.url.contains("/alpha/billing/subscriptions?orgId=org%2Fa") {
            r#"{"planId":"individual-pro-v1","status":"active","currentPeriodEnd":1900000000}"#
        } else { panic!("unexpected synthetic request") };
        Ok(Response { status: self.status.load(Ordering::SeqCst) as u16, body: body.into() })
    }
}
fn http(store: Arc<Store>) -> Arc<Http> {
    Arc::new(Http { calls: AtomicUsize::new(0), status: AtomicUsize::new(200), store, switch_during: AtomicUsize::new(0) })
}
fn coordinator(id: &str, source: Arc<dyn UsageSource>) -> Coordinator {
    let entry = catalog().unwrap().into_iter().find(|e| e.id == id).unwrap();
    Coordinator::new_without_sampling(vec![entry], vec![(id.into(), sanitized(source))], Arc::new(SystemClock::default())).unwrap()
}
fn refresh(c: &Coordinator, rx: &mpsc::Receiver<Event>) -> StateView {
    c.request_refresh().unwrap();
    c.tick();
    match rx.recv_timeout(Duration::from_secs(3)).unwrap() { Event::StateChanged(state) => state, _ => panic!("sampling must remain disabled") }
}

#[test]
fn real_opencode_pipeline_handles_switch_failure_and_missing_without_stale_accounts() {
    let store = Arc::new(Store(Mutex::new(Key::Value("synthetic-a"))));
    let transport = http(store.clone());
    let source = Arc::new(CheckedKey::new(transport.clone(), store.clone(), Kind::OpenCode));
    let mut c = coordinator("opencode-go", source);
    let rx = c.subscribe();
    let first = refresh(&c, &rx);
    let row = project(&first.providers[0]);
    assert!((row.primary.unwrap() - 0.65).abs() < 1e-9);
    assert_eq!(row.primary_reset, Some(1_900_000_000));
    assert!(first.providers[0].history_key.is_none() && first.last_sample_at.is_none());

    transport.status.store(503, Ordering::SeqCst);
    let failed = refresh(&c, &rx);
    assert_eq!(project(&failed.providers[0]).primary, row.primary);
    assert!(project(&failed.providers[0]).status.contains("이전"));

    *store.0.lock().unwrap() = Key::Value("synthetic-b");
    let before = transport.calls.load(Ordering::SeqCst);
    let changed = refresh(&c, &rx);
    assert_eq!(transport.calls.load(Ordering::SeqCst), before);
    assert_eq!(project(&changed.providers[0]).primary, None);
    assert_eq!(project(&changed.providers[0]).status, "계정 변경 · 다시 조회");
    let failed_new = refresh(&c, &rx);
    assert_eq!(project(&failed_new.providers[0]).primary, None);

    transport.status.store(200, Ordering::SeqCst);
    let recovered = refresh(&c, &rx);
    assert!((project(&recovered.providers[0]).primary.unwrap() - 0.65).abs() < 1e-9);
    *store.0.lock().unwrap() = Key::Unavailable;
    let unavailable = refresh(&c, &rx);
    assert_eq!(project(&unavailable.providers[0]).status, "자격 증명 조회 오류");
    assert!(project(&unavailable.providers[0]).primary.is_none());
    *store.0.lock().unwrap() = Key::Missing;
    let missing = refresh(&c, &rx);
    assert_eq!(project(&missing.providers[0]).status, "등록 안 됨");
    assert!(!format!("{:?}", project(&unavailable.providers[0])).contains("private"));
    c.shutdown();
}

#[test]
fn real_command_code_pipeline_uses_three_requests_and_discards_midflight_switch() {
    let store = Arc::new(Store(Mutex::new(Key::Value("synthetic-a"))));
    let transport = http(store.clone());
    let mut c = coordinator("commandcode", Arc::new(CheckedKey::new(transport.clone(), store.clone(), Kind::CommandCode)));
    let rx = c.subscribe();
    let first = refresh(&c, &rx);
    let row = project(&first.providers[0]);
    assert_eq!(transport.calls.load(Ordering::SeqCst), 3);
    assert!((row.primary.unwrap() - 0.75).abs() < 1e-9);
    assert!((row.secondary.unwrap() - 0.8).abs() < 1e-9);
    assert!(first.providers[0].history_key.is_none());
    transport.switch_during.store(1, Ordering::SeqCst);
    let changed = refresh(&c, &rx);
    assert!(project(&changed.providers[0]).primary.is_none());
    assert_eq!(project(&changed.providers[0]).status, "계정 변경 · 다시 조회");
    c.shutdown();
}

// The first outer load returns A, then changes the underlying item to B. The
// first HTTP call restores A. An independently reloading inner source would
// send B between the outer A reads (the original OpenCode bug).
struct AbaStore { current: Mutex<&'static str>, reads: AtomicUsize }
impl CredentialStore for AbaStore {
    fn load(&self, _: &str) -> Result<Option<String>, ProviderError> {
        let mut current = self.current.lock().unwrap();
        let selected = *current;
        if self.reads.fetch_add(1, Ordering::SeqCst) == 0 { *current = "synthetic-b"; }
        Ok(Some(selected.into()))
    }
    fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> { panic!("read-only") }
    fn delete(&self, _: &str) -> Result<(), ProviderError> { panic!("read-only") }
}
struct AbaHttp { store: Arc<AbaStore>, bearers: Mutex<Vec<String>> }
impl Transport for AbaHttp {
    fn get(&self, req: Request<'_>) -> Result<Response, ProviderError> {
        self.bearers.lock().unwrap().push(req.bearer.into());
        *self.store.current.lock().unwrap() = "synthetic-a";
        let body = if req.url == quotra_providers::opencode::USAGE_URL {
            if req.bearer == "synthetic-a" { r#"{"usage":{"monthly":{"percent":35}}}"# }
            else { r#"{"usage":{"monthly":{"percent":90}}}"# }
        } else if req.url.ends_with("/alpha/whoami?limits=1") {
            r#"{"data":{"org":{"id":"org/a"}}}"#
        } else if req.url.contains("/alpha/billing/credits?") {
            if req.bearer == "synthetic-a" { r#"{"credits":{"monthlyCredits":60},"windowLimits":{"fiveHour":{"used":2,"cap":10}}}"# }
            else { r#"{"credits":{"monthlyCredits":8},"windowLimits":{"fiveHour":{"used":9,"cap":10}}}"# }
        } else if req.url.contains("/alpha/billing/subscriptions?") {
            r#"{"planId":"individual-pro-v1","status":"active","currentPeriodEnd":1900000000}"#
        } else { panic!("unexpected synthetic request") };
        Ok(Response { status: 200, body: body.into() })
    }
}

// Negative control: the former independent OpenCode load really does send B
// even though the outer observations both see A. No production source uses it.
#[test]
fn aba_fixture_reproduces_the_unbound_opencode_failure() {
    let store = Arc::new(AbaStore { current: Mutex::new("synthetic-a"), reads: AtomicUsize::new(0) });
    let http = Arc::new(AbaHttp { store: store.clone(), bearers: Mutex::new(Vec::new()) });
    let before = store.load(quotra_providers::auth::OPENCODE_RESOURCE).unwrap().unwrap();
    let mut c = coordinator("opencode-go", Arc::new(ProviderSource::opencode_go(http.clone(), store.clone())));
    let rx = c.subscribe();
    let state = refresh(&c, &rx);
    let after = store.load(quotra_providers::auth::OPENCODE_RESOURCE).unwrap().unwrap();
    assert_eq!(before, "synthetic-a");
    assert_eq!(after, before);
    assert_eq!(&*http.bearers.lock().unwrap(), &["synthetic-b"]);
    assert!((project(&state.providers[0]).primary.unwrap() - 0.1).abs() < 1e-9);
    c.shutdown();
}

#[test]
fn aba_uses_outer_key_for_every_actual_provider_request() {
    for (id, kind, calls, expected) in [("opencode-go", Kind::OpenCode, 1, 0.65), ("commandcode", Kind::CommandCode, 3, 0.75)] {
        let store = Arc::new(AbaStore { current: Mutex::new("synthetic-a"), reads: AtomicUsize::new(0) });
        let http = Arc::new(AbaHttp { store: store.clone(), bearers: Mutex::new(Vec::new()) });
        let source = Arc::new(CheckedKey::new(http.clone(), store.clone(), kind));
        let mut c = coordinator(id, source.clone());
        let rx = c.subscribe();
        let state = refresh(&c, &rx);
        let row = project(&state.providers[0]);
        assert!((row.primary.unwrap() - expected).abs() < 1e-9);
        assert_eq!(&*http.bearers.lock().unwrap(), &vec!["synthetic-a"; calls]);
        assert_eq!(store.reads.load(Ordering::SeqCst), 2);
        assert!(source.visible(&state.providers[0].note));
        assert!(state.providers[0].history_key.is_none());
        assert!(!format!("{row:?}").contains("synthetic"));
        c.shutdown();
    }
}

#[test]
fn detected_midflight_changes_and_disconnects_never_rebind_old_values() {
    for (id, kind) in [("opencode-go", Kind::OpenCode), ("commandcode", Kind::CommandCode)] {
        for mode in [1, 2, 3] {
            for status in [200, 503] {
                let store = Arc::new(Store(Mutex::new(Key::Value("synthetic-a"))));
                let transport = http(store.clone());
                let source = Arc::new(CheckedKey::new(transport.clone(), store.clone(), kind));
                let mut c = coordinator(id, source.clone());
                let rx = c.subscribe();
                let old = refresh(&c, &rx).providers.remove(0);
                assert!(source.visible(&old.note));
                transport.status.store(status, Ordering::SeqCst);
                transport.switch_during.store(mode, Ordering::SeqCst);
                let changed = refresh(&c, &rx).providers.remove(0);
                assert!(!changed.linked);
                assert!(project(&changed).primary.is_none());
                assert!(!source.visible(&old.note));
                assert!(!format!("{:?}", project(&changed)).contains("private"));
                *store.0.lock().unwrap() = Key::Value("synthetic-b");
                transport.status.store(200, Ordering::SeqCst);
                let recovered = refresh(&c, &rx).providers.remove(0);
                assert!(source.visible(&recovered.note));
                assert!(!source.visible(&old.note));
                assert_ne!(old.note, recovered.note);
                assert!(recovered.history_key.is_none());
                c.shutdown();
            }
        }
    }
}

#[test]
fn live_snapshot_observation_markers_and_expiry_hide_old_copies() {
    for (id, kind) in [("opencode-go", Kind::OpenCode), ("commandcode", Kind::CommandCode)] {
        let store = Arc::new(Store(Mutex::new(Key::Value("synthetic-a"))));
        let transport = http(store.clone());
        let source = Arc::new(CheckedKey::new(transport.clone(), store, kind));
        let c = coordinator(id, source.clone());
        let rx = c.subscribe();
        let old = refresh(&c, &rx).providers.remove(0);
        let codex = Arc::new(codex_bound::BoundCodex::system(transport));
        let mut backend = Backend { engine: Engine::LiveBound { coordinator: c, codex, claude: Arc::new(claude_bound::BoundClaude::unavailable_for_test()), command: source.clone(), opencode: source.clone() }, credit: credit::Credit::demo() };
        assert!(backend.snapshot()[0].primary.is_some());
        let Engine::LiveBound { coordinator, .. } = &backend.engine else { unreachable!() };
        let current = refresh(coordinator, &rx).providers.remove(0);
        assert_ne!(old.note, current.note);
        assert!(!source.visible(&old.note));
        assert!(source.visible(&current.note));
        assert!(backend.snapshot()[0].primary.is_some());
        source.expire_for_test();
        assert!(backend.snapshot()[0].primary.is_none());
        assert_eq!(backend.snapshot()[0].status, "조회 중 또는 값 만료");
        backend.shutdown();
    }
}

#[test]
fn cancelled_worker_keeps_busy_gate_until_actual_io_finishes() {
    struct GateHttp { inner: Arc<Http>, entered: mpsc::Sender<()>, release: Mutex<mpsc::Receiver<()>>, first: AtomicUsize }
    impl Transport for GateHttp {
        fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
            if self.first.fetch_add(1, Ordering::SeqCst) == 0 {
                self.entered.send(()).unwrap();
                self.release.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
            }
            self.inner.get(request)
        }
    }
    for (id, kind) in [("opencode-go", Kind::OpenCode), ("commandcode", Kind::CommandCode)] {
        let store = Arc::new(Store(Mutex::new(Key::Value("synthetic-a"))));
        let inner = http(store.clone());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let transport = Arc::new(GateHttp { inner: inner.clone(), entered: entered_tx, release: Mutex::new(release_rx), first: AtomicUsize::new(0) });
        let source = Arc::new(CheckedKey::new(transport, store.clone(), kind));
        let mut first = coordinator(id, source.clone());
        first.tick();
        entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        first.shutdown_detached();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while source.busy_for_test().0 { assert!(std::time::Instant::now() < deadline); std::thread::sleep(Duration::from_millis(5)); }
        assert!(source.busy_for_test().1, "detached HTTP worker must retain binding");
        *store.0.lock().unwrap() = Key::Value("synthetic-b");
        let mut second = coordinator(id, source.clone());
        let rx = second.subscribe();
        let busy = refresh(&second, &rx);
        assert!(busy.providers[0].error.is_some());
        assert!(busy.providers[0].primary.is_none());
        assert_eq!(inner.calls.load(Ordering::SeqCst), 0);
        release_tx.send(()).unwrap();
        while source.busy_for_test().1 { assert!(std::time::Instant::now() < deadline); std::thread::sleep(Duration::from_millis(5)); }
        // The already-entered request may finish with A, but cancellation must
        // prevent any later Command Code billing request.
        assert_eq!(inner.calls.load(Ordering::SeqCst), 1);
        let changed = refresh(&second, &rx);
        assert!(!changed.providers[0].linked);
        assert!(changed.providers[0].primary.is_none());
        let recovered = refresh(&second, &rx);
        assert!(recovered.providers[0].primary.is_some());
        second.shutdown();
    }
}

#[test]
fn timeout_retains_busy_gate_and_preserves_provider_disconnect_policy() {
    struct TimeoutHttp { inner: Arc<Http>, block: AtomicUsize, entered: mpsc::Sender<()>, release: Mutex<mpsc::Receiver<()>> }
    impl Transport for TimeoutHttp {
        fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
            if self.block.swap(0, Ordering::SeqCst) == 1 {
                self.entered.send(()).unwrap();
                self.release.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
            }
            self.inner.get(request)
        }
    }
    for (id, kind, disconnect) in [("opencode-go", Kind::OpenCode, false), ("commandcode", Kind::CommandCode, true)] {
        let store = Arc::new(Store(Mutex::new(Key::Value("synthetic-a"))));
        let inner = http(store.clone());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let transport = Arc::new(TimeoutHttp { inner: inner.clone(), block: AtomicUsize::new(0), entered: entered_tx, release: Mutex::new(release_rx) });
        let source = Arc::new(CheckedKey::new(transport.clone(), store.clone(), kind).with_timeout_for_test(Duration::from_millis(300)));
        let mut c = coordinator(id, source.clone());
        let rx = c.subscribe();
        let old = refresh(&c, &rx).providers.remove(0);
        assert!(source.visible(&old.note));
        transport.block.store(1, Ordering::SeqCst);
        let timeout = refresh(&c, &rx).providers.remove(0);
        entered_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(source.busy_for_test().1);
        assert_eq!(timeout.linked, !disconnect);
        assert_eq!(project(&timeout).primary.is_none(), disconnect);
        assert_eq!(source.visible(&old.note), !disconnect);
        let calls = inner.calls.load(Ordering::SeqCst);
        let busy = refresh(&c, &rx).providers.remove(0);
        assert!(busy.error.is_some());
        assert_eq!(inner.calls.load(Ordering::SeqCst), calls);
        *store.0.lock().unwrap() = Key::Value("synthetic-b");
        release_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while source.busy_for_test().1 { assert!(std::time::Instant::now() < deadline); std::thread::sleep(Duration::from_millis(5)); }
        assert_eq!(inner.calls.load(Ordering::SeqCst), calls + 1);
        let changed = refresh(&c, &rx).providers.remove(0);
        assert!(!changed.linked && project(&changed).primary.is_none());
        assert!(!source.visible(&old.note));
        c.shutdown();
    }
}

#[test]
fn snapshot_never_waits_for_secret_store_and_manual_refresh_hides_values() {
    struct BlockingStore { entered: mpsc::Sender<()>, release: Mutex<mpsc::Receiver<()>>, block: AtomicUsize, reads: AtomicUsize }
    impl CredentialStore for BlockingStore {
        fn load(&self, _: &str) -> Result<Option<String>, ProviderError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if self.block.swap(0, Ordering::SeqCst) == 1 {
                self.entered.send(()).unwrap();
                self.release.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
            }
            Ok(Some("synthetic-a".into()))
        }
        fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> { panic!("read-only") }
        fn delete(&self, _: &str) -> Result<(), ProviderError> { panic!("read-only") }
    }
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let store = Arc::new(BlockingStore { entered: entered_tx, release: Mutex::new(release_rx), block: AtomicUsize::new(0), reads: AtomicUsize::new(0) });
    let fake = http(Arc::new(Store(Mutex::new(Key::Value("synthetic-a")))));
    let source = Arc::new(CheckedKey::new(fake.clone(), store.clone(), Kind::OpenCode));
    let c = coordinator("opencode-go", source.clone());
    let rx = c.subscribe();
    refresh(&c, &rx);
    let codex = Arc::new(codex_bound::BoundCodex::system(fake));
    let mut backend = Backend { engine: Engine::LiveBound { coordinator: c, codex, claude: Arc::new(claude_bound::BoundClaude::unavailable_for_test()), command: source.clone(), opencode: source }, credit: credit::Credit::demo() };
    assert!(backend.snapshot()[0].primary.is_some());
    store.block.store(1, Ordering::SeqCst);
    let Engine::LiveBound { coordinator, .. } = &backend.engine else { unreachable!() };
    coordinator.request_refresh().unwrap(); coordinator.tick();
    entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let reads = store.reads.load(Ordering::SeqCst);
    let start = std::time::Instant::now();
    assert!(backend.snapshot()[0].primary.is_some());
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(reads, store.reads.load(Ordering::SeqCst));
    backend.refresh();
    assert!(backend.snapshot()[0].primary.is_none());
    rx.recv_timeout(Duration::from_secs(3)).unwrap(); // clear event
    release_tx.send(()).unwrap();
    assert!(rx.recv_timeout(Duration::from_millis(150)).is_err(), "invalidated completion must not publish");
    assert!(backend.snapshot()[0].primary.is_none());
    let Engine::LiveBound { coordinator, .. } = &backend.engine else { unreachable!() };
    coordinator.tick();
    rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(backend.snapshot()[0].primary.is_some());
    backend.shutdown();
}

struct FakeCodex;
impl CodexBackend for FakeCodex {
    fn fetch(&self, _: &dyn Transport, _: &str, _: &CodexAuth, now: chrono::DateTime<Utc>) -> codex::FetchResult {
        codex::parse_raw(r#"{"private":"sensitive","rate_limit":{"primary_window":{"used_percent":25,"limit_window_seconds":604800,"resets_in_seconds":3600},"secondary_window":{"used_percent":40,"limit_window_seconds":18000,"resets_in_seconds":1200}}}"#, "synthetic-private-endpoint", now)
    }
}
#[test]
fn codex_real_parser_and_scheduler_project_safe_remaining_windows() {
    let store = Arc::new(Store(Mutex::new(Key::Missing)));
    let source = ProviderSource::codex_with_backend(http(store), codex::DEFAULT_HOST, CodexAuth::Discover, Arc::new(FakeCodex));
    let mut c = coordinator("codex", Arc::new(source));
    let rx = c.subscribe();
    let state = refresh(&c, &rx);
    let row = project(&state.providers[0]);
    assert_eq!(row.primary, Some(0.75));
    assert_eq!(row.secondary, Some(0.6));
    assert!(row.primary_reset.unwrap() > Utc::now().timestamp());
    assert!(state.providers[0].history_key.is_none());
    assert!(!format!("{row:?}").contains("sensitive"));
    c.shutdown();
}

#[test]
fn detached_shutdown_cancels_blocked_provider_without_late_publication() {
    struct Blocked {
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
        returned: mpsc::Sender<()>,
    }
    impl Transport for Blocked {
        fn get(&self, _: Request<'_>) -> Result<Response, ProviderError> {
            self.entered.send(()).unwrap();
            self.release.lock().unwrap().recv_timeout(Duration::from_secs(3)).unwrap();
            self.returned.send(()).unwrap();
            Ok(Response { status: 200, body: r#"{"usage":{"monthly":{"percent":35}}}"#.into() })
        }
    }
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (returned_tx, returned_rx) = mpsc::channel();
    let store = Arc::new(Store(Mutex::new(Key::Value("synthetic-a"))));
    let transport = Arc::new(Blocked { entered: entered_tx, release: Mutex::new(release_rx), returned: returned_tx });
    let mut c = coordinator("opencode-go", Arc::new(CheckedKey::new(transport, store, Kind::OpenCode)));
    let rx = c.subscribe();
    c.tick();
    entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let start = std::time::Instant::now();
    c.shutdown_detached();
    assert!(start.elapsed() < Duration::from_secs(2));
    release_tx.send(()).unwrap();
    returned_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(rx.recv_timeout(Duration::from_millis(150)).is_err());
    assert!(project(&c.state().providers[0]).primary.is_none());
}

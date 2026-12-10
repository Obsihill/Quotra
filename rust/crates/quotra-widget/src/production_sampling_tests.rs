//! Production wiring with synthetic sources only; no live services or settings.
use super::*;
use std::sync::{atomic::AtomicUsize, mpsc, Mutex};
use quotra_providers::{ProviderSnapshot, WindowUsage};
use quotra_runtime::Event;

const MARKER: &str = "untrusted-synthetic-history-secret";
fn catalog(id: &str) -> Vec<CatalogEntry> {
    vec![CatalogEntry { id: id.into(), ..Default::default() }]
}
fn snapshot(n: usize) -> ProviderSnapshot {
    ProviderSnapshot {
        primary: Some(WindowUsage { used: 0.4, resets_at: None }),
        history_key: Some(MARKER.into()),
        note: Some(format!("synthetic-{n}")),
        ..Default::default()
    }
}
fn receive(rx: &mpsc::Receiver<Event>) -> quotra_runtime::StateView {
    match rx.recv_timeout(Duration::from_secs(10)).expect("synthetic completion timed out") {
        Event::StateChanged(v) => v,
        Event::Sampled(_) => panic!("production must never sample"),
    }
}
fn assert_empty(history: &UsageHistory) {
    // total_samples alone cannot detect empty retained series.
    assert_eq!(format!("{history:?}"), format!("{:?}", UsageHistory::new()));
}

#[test]
fn production_accepts_65537_wrapped_successes_without_series_or_keys() {
    struct Counter(Arc<AtomicUsize>);
    impl UsageSource for Counter {
        fn fetch(&self, _: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
            Ok(snapshot(self.0.fetch_add(1, Ordering::SeqCst)))
        }
    }
    let count = Arc::new(AtomicUsize::new(0));
    let history = Arc::new(UsageHistory::new());
    let clock = Arc::new(SyntheticClock::new());
    let source = wrap_source("commandcode", Arc::new(Counter(count.clone())));
    let mut c = build_coordinator(catalog("commandcode"), vec![("commandcode".into(), source)], history.clone(), clock.clone(), false).unwrap();
    assert_eq!(Arc::strong_count(&history), 1, "production runtime must not hold history");
    let rx = c.subscribe();
    for n in 0..65_537 {
        if n != 0 { c.request_refresh().unwrap(); }
        c.tick();
        let v = receive(&rx);
        assert_eq!(v.providers[0].note, format!("synthetic-{n}"));
        assert_eq!(v.providers[0].primary.as_ref().unwrap().used, 0.4);
        assert!(v.providers[0].history_key.is_none());
        assert!(v.last_sample_at.is_none());
        assert!(!format!("{v:?}").contains(MARKER));
        clock.advance();
    }
    assert_eq!(count.load(Ordering::SeqCst), 65_537);
    assert_empty(&history);
    let v = c.state();
    let model = crate::forecast::production_model(&v.providers[0], &history, clock.now().fixed_offset());
    assert_eq!(model.default_text, "예측 미지원");
    assert!(matches!(model.forecast, quotra_forecast_ui::ForecastView::Unknown { .. }));
    c.shutdown();
    assert!(c.state().last_sample_at.is_none());
    assert!(rx.try_iter().all(|event| !matches!(event, Event::Sampled(_))));
    assert_empty(&history);
}

#[test]
fn production_real_adapter_wiring_accepts_synthetic_four_sources_and_no_keys() {
    let catalog = crate::catalog().unwrap();
    let http: SharedTransport = Arc::new(FakeHttp);
    let store: SharedStore = Arc::new(FakeStore);
    let mut sources = Vec::new();
    add_sources(&catalog, &mut sources,
        ProviderSource::codex_with_backend(http.clone(), codex::DEFAULT_HOST, CodexAuth::AuthFile(PathBuf::from("never-read")), Arc::new(FakeCodex)),
        ProviderSource::command_code(http.clone(), store.clone()), ProviderSource::opencode_go(http, store), false);
    add_claude(&catalog, &mut sources, Arc::new(ClaudeSource::with_clock(FakeClaudeCredentials, FakeClaudeTransport, || 1_700_000_000)), false);
    let history = Arc::new(UsageHistory::new());
    let clock = Arc::new(SyntheticClock::new());
    let mut c = build_coordinator(catalog, sources, history.clone(), clock.clone(), false).unwrap();
    let rx = c.subscribe();
    c.start().unwrap();
    let state = loop {
        let v = receive(&rx);
        assert!(v.last_sample_at.is_none());
        assert!(v.providers.iter().all(|p| p.history_key.is_none()));
        if v.providers.iter().all(|p| p.primary.is_some()) { break v; }
    };
    assert_eq!(state.providers.len(), 4);
    for p in &state.providers {
        assert!(p.linked && p.error.is_none());
        assert_eq!(crate::forecast::production_model(p, &history, clock.now().fixed_offset()).default_text, "예측 미지원");
    }
    assert_empty(&history);
    c.shutdown();
}

#[test]
fn separate_synthetic_smoke_coordinator_still_samples() {
    let history = Arc::new(UsageHistory::new());
    let (mut c, clock, returned_history, mode) = coordinator(catalog("claude"), false, true, false, history.clone()).unwrap();
    assert!(mode.is_none());
    assert!(Arc::ptr_eq(&history, &returned_history));
    let clock = clock.unwrap();
    let rx = c.subscribe();
    c.tick();
    let state = receive(&rx);
    let provider = &state.providers[0];
    let key = provider.history_key.as_ref().unwrap();
    assert!(key.starts_with("claude-observation-"));
    assert_eq!(provider.primary.as_ref().unwrap().used, 0.35);
    clock.advance();
    c.tick();
    let sampled = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(matches!(sampled, Event::Sampled(_)));
    assert!(c.state().last_sample_at.is_some());
    assert_eq!(history.points(key, quotra_core::UsageWindow::Primary).len(), 1);
    c.shutdown();
}

#[test]
fn sentinel_detection_precedes_redaction_and_failures_are_preserved() {
    struct Fixed(Result<ProviderSnapshot, FetchError>);
    impl UsageSource for Fixed {
        fn fetch(&self, _: &CancellationToken) -> Result<ProviderSnapshot, FetchError> { self.0.clone() }
    }
    struct Probe { inner: Arc<dyn UsageSource>, result: mpsc::Sender<Result<ProviderSnapshot, FetchError>> }
    impl UsageSource for Probe {
        fn fetch(&self, token: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
            let result = self.inner.fetch(token);
            self.result.send(result.clone()).unwrap();
            result
        }
    }
    let probe = |source| {
        let (tx, rx) = mpsc::channel();
        let mut c = build_coordinator(catalog("claude"), vec![("claude".into(), Arc::new(Probe { inner: source, result: tx }))], Arc::new(UsageHistory::new()), Arc::new(SyntheticClock::new()), false).unwrap();
        c.tick();
        let result = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        c.shutdown();
        result
    };
    for id in ["commandcode", "opencode-go"] {
        let missing = wrap_source(id, Arc::new(Fixed(Ok(ProviderSnapshot::default()))));
        assert!(matches!(probe(missing), Err(FetchError::NotConnected(_))));
        let key_only = wrap_source(id, Arc::new(Fixed(Ok(ProviderSnapshot { history_key: Some(MARKER.into()), ..Default::default() }))));
        assert!(probe(key_only).unwrap().history_key.is_none());
        let note = wrap_source(id, Arc::new(Fixed(Ok(ProviderSnapshot { note: Some("credit 7".into()), ..Default::default() }))));
        assert_eq!(probe(note).unwrap().note.as_deref(), Some("credit 7"));
        for failure in [FetchError::NotConnected("synthetic disconnect".into()), FetchError::Failed("synthetic failure".into())] {
            let source = wrap_source(id, Arc::new(Fixed(Err(failure.clone()))));
            assert_eq!(probe(source).unwrap_err(), failure);
        }
    }
}

#[test]
fn production_claude_auth_failure_and_account_change_remain_fail_closed() {
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicI64;
    struct Accounts(VecDeque<&'static str>);
    impl CredentialSource for Accounts {
        fn read_credential(&mut self) -> Result<Credential, ClaudeError> {
            let token = self.0.pop_front().ok_or(ClaudeError::NotConnected)?;
            parse_credential(&format!(r#"{{"claudeAiOauth":{{"accessToken":"{token}","subscriptionType":"pro","scopes":["user:profile"]}}}}"#))
        }
    }
    struct Responses(VecDeque<UsageResponse>, Arc<AtomicUsize>);
    impl UsageTransport for Responses {
        fn get_usage(&mut self, _: &str, _: &str) -> Result<UsageResponse, ClaudeError> {
            self.1.fetch_add(1, Ordering::SeqCst);
            self.0.pop_front().ok_or(ClaudeError::Network)
        }
    }
    let response = |status, body: &str| UsageResponse { status, body: body.into(), retry_after: None };
    let now = Arc::new(AtomicI64::new(1_700_000_000));
    let source_clock = now.clone();
    let requests = Arc::new(AtomicUsize::new(0));
    let source = Arc::new(ClaudeSource::with_clock(
        Accounts(vec!["a", "a", "a", "a", "a", "a", "b"].into()),
        Responses(vec![response(200, r#"{"seven_day":{"utilization":35}}"#), response(403, "private synthetic body"),
            response(429, "private synthetic body"), response(401, "private synthetic body"),
            response(200, r#"{"seven_day":{"utilization":55}}"#)].into(), requests.clone()),
        move || source_clock.load(Ordering::SeqCst),
    ));
    let history = Arc::new(UsageHistory::new());
    let mut c = build_coordinator(catalog("claude"), vec![("claude".into(), wrap_source("claude", source))], history.clone(), Arc::new(SyntheticClock::new()), false).unwrap();
    let rx = c.subscribe();
    c.start().unwrap();
    let first = receive(&rx);
    assert_eq!(first.providers[0].primary.as_ref().unwrap().used, 0.35);
    assert!(first.providers[0].history_key.is_none());
    c.request_refresh().unwrap();
    let denied = receive(&rx);
    assert!(denied.providers[0].error.as_ref().unwrap().contains("403"));
    assert_eq!(denied.providers[0].primary.as_ref().unwrap().used, 0.35);
    assert!(!format!("{denied:?}").contains("private synthetic body"));
    c.request_refresh().unwrap();
    let limited = receive(&rx);
    assert!(limited.providers[0].error.as_ref().unwrap().contains("rate limited"));
    assert_eq!(limited.providers[0].primary.as_ref().unwrap().used, 0.35);
    assert_eq!(requests.load(Ordering::SeqCst), 3);
    c.request_refresh().unwrap();
    let suspended = receive(&rx);
    assert!(suspended.providers[0].error.as_ref().unwrap().contains("rate limited"));
    assert_eq!(requests.load(Ordering::SeqCst), 3, "backoff must suppress the synthetic transport");
    now.fetch_add(121, Ordering::SeqCst);
    c.request_refresh().unwrap();
    let disconnected = receive(&rx);
    assert!(!disconnected.providers[0].linked);
    assert!(disconnected.providers[0].primary.is_none());
    c.request_refresh().unwrap();
    let switched = receive(&rx);
    assert!(!switched.providers[0].linked);
    assert!(switched.providers[0].primary.is_none());
    assert!(switched.providers[0].note.contains("account changed"));
    assert!(switched.last_sample_at.is_none());
    assert_empty(&history);
    c.shutdown();
}

#[test]
fn production_replacement_discards_late_success_and_error_and_stop_discards_completion() {
    for (stop, late_error) in [(false, false), (false, true), (true, false), (true, true)] {
        struct Blocked { started: mpsc::Sender<()>, release: Mutex<mpsc::Receiver<()>>, dropped: mpsc::Sender<()>, error: bool }
        impl Drop for Blocked { fn drop(&mut self) { let _ = self.dropped.send(()); } }
        impl UsageSource for Blocked {
            fn fetch(&self, _: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
                self.started.send(()).unwrap();
                self.release.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
                if self.error { Err(FetchError::Failed("late error".into())) } else { Ok(snapshot(99)) }
            }
        }
        struct New;
        impl UsageSource for New {
            fn fetch(&self, _: &CancellationToken) -> Result<ProviderSnapshot, FetchError> { Ok(snapshot(1)) }
        }
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (dropped_tx, dropped_rx) = mpsc::channel();
        let old = wrap_source("claude", Arc::new(Blocked { started: started_tx, release: Mutex::new(release_rx), dropped: dropped_tx, error: late_error }));
        let history = Arc::new(UsageHistory::new());
        let mut c = build_coordinator(catalog("claude"), vec![("claude".into(), old)], history.clone(), Arc::new(SyntheticClock::new()), false).unwrap();
        let rx = c.subscribe();
        c.start().unwrap();
        started_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        if stop {
            c.shutdown_detached();
            release_tx.send(()).unwrap();
            assert!(c.state().providers[0].primary.is_none());
            assert!(c.state().providers[0].error.is_none());
            drop(c);
            dropped_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(matches!(rx.recv_timeout(Duration::from_secs(10)), Err(mpsc::RecvTimeoutError::Disconnected)));
        } else {
            c.set_source("claude", Some(wrap_source("claude", Arc::new(New)))).unwrap();
            let cleared = receive(&rx);
            assert!(cleared.providers[0].primary.is_none());
            release_tx.send(()).unwrap();
            let v = receive(&rx);
            assert_eq!(v.providers[0].note, "synthetic-1");
            assert!(v.providers[0].error.is_none());
            assert!(v.providers[0].history_key.is_none());
            assert!(v.last_sample_at.is_none());
            c.shutdown();
        }
        assert_empty(&history);
    }
}

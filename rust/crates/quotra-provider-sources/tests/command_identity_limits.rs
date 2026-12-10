//! Executable counterexamples, not assertions of a safe forecast identity.
use chrono::{Duration as ChronoDuration, Utc};
use quotra_app_core::{sample, CatalogEntry, ProviderState};
use quotra_core::{UsageHistory, UsageWindow};
use quotra_provider_sources::ProviderSource;
use quotra_providers::{
    auth::CredentialStore,
    command_code,
    http::{Request, Response, Transport},
    ProviderError, ProviderSnapshot,
};
use quotra_runtime::{Coordinator, Event, SystemClock, UsageSource};
use std::sync::{atomic::{AtomicUsize, Ordering}, mpsc, Arc, Mutex};
use std::time::Duration;

const KEY_A: &str = "synthetic-key-a";
const KEY_B: &str = "synthetic-key-b";
const ORG: &str = "synthetic-org";

struct FakeStore(Mutex<String>);
impl CredentialStore for FakeStore {
    fn load(&self, _: &str) -> Result<Option<String>, ProviderError> {
        Ok(Some(self.0.lock().unwrap().clone()))
    }
    fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> {
        panic!("unexpected write")
    }
    fn delete(&self, _: &str) -> Result<(), ProviderError> {
        panic!("unexpected delete")
    }
}

// No URLs leave this fake. The fixture intentionally allows independent identities,
// plans and resets so that the current API's observable behavior can be compared.
struct FakeHttp {
    identity: &'static str,
    subscription: &'static str,
}
impl Transport for FakeHttp {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        let body = if request.url.contains("/whoami") {
            self.identity
        } else if request.url.contains("/credits") {
            r#"{"credits":{"monthlyCredits":5}}"#
        } else {
            self.subscription
        };
        Ok(Response {
            status: 200,
            body: body.into(),
        })
    }
}
fn fetch(key: &str, identity: &'static str, subscription: &'static str) -> ProviderSnapshot {
    command_code::fetch_with_key(
        &FakeHttp {
            identity,
            subscription,
        },
        command_code::DEFAULT_BASE,
        key,
    )
    .unwrap()
}
const ORG_USER_A: &str = r#"{"org":{"id":"synthetic-org"},"user":{"id":"synthetic-user-a"}}"#;
const ORG_USER_B: &str = r#"{"org":{"id":"synthetic-org"},"user":{"id":"synthetic-user-b"}}"#;
const OTHER_ORG: &str = r#"{"org":{"id":"synthetic-other-org"},"user":{"id":"synthetic-user-a"}}"#;
const PLAN_A: &str =
    r#"{"planId":"individual-go","status":"active","currentPeriodEnd":"2027-01-01T00:00:00Z"}"#;
const PLAN_B: &str =
    r#"{"planId":"individual-pro","status":"active","currentPeriodEnd":"2027-01-01T00:00:00Z"}"#;
const NEW_WINDOW: &str =
    r#"{"planId":"individual-go","status":"active","currentPeriodEnd":"2027-02-01T00:00:00Z"}"#;

#[test]
fn rotations_owners_org_plan_and_window_are_not_proven_by_legacy_key() {
    let a = fetch(KEY_A, ORG_USER_A, PLAN_A);
    let rotated = fetch(KEY_B, ORG_USER_A, PLAN_A);
    let different_owner = fetch(KEY_B, ORG_USER_B, PLAN_A);
    let different_org = fetch(KEY_A, OTHER_ORG, PLAN_A);
    let different_plan = fetch(KEY_A, ORG_USER_A, PLAN_B);
    let next_window = fetch(KEY_A, ORG_USER_A, NEW_WINDOW);
    // A different credential can be the same identity, but also a different user
    // in the same organization; the legacy key cannot distinguish those cases.
    assert_eq!(a.history_key, rotated.history_key);
    assert_eq!(a.history_key, different_owner.history_key);
    assert_ne!(a.history_key, different_org.history_key);
    assert_ne!(a.history_key, different_plan.history_key);
    assert_eq!(a.history_key, next_window.history_key);
    assert_ne!(
        a.primary.unwrap().resets_at,
        next_window.primary.unwrap().resets_at
    );
    let legacy = a.history_key.unwrap();
    assert!(
        !legacy.contains(KEY_A) && !legacy.contains(ORG) && !legacy.contains("synthetic-user-a")
    );
}

#[test]
fn org_and_user_namespaces_can_alias_and_missing_identity_falls_back_to_key() {
    let org = fetch(KEY_A, r#"{"org":{"id":"synthetic-same"}}"#, PLAN_A);
    let user = fetch(KEY_B, r#"{"user":{"id":"synthetic-same"}}"#, PLAN_A);
    assert_eq!(org.history_key, user.history_key); // same digest input, no hash collision needed
    let missing_a = fetch(KEY_A, "{}", PLAN_A);
    let missing_b = fetch(KEY_B, "{}", PLAN_A);
    assert_ne!(missing_a.history_key, missing_b.history_key); // hashed credential, not verified owner
}

#[test]
fn untrusted_plan_can_inject_sensitive_text_into_legacy_history_key() {
    let snapshot = fetch(
        KEY_A,
        ORG_USER_A,
        r#"{"planId":"individual-go-synthetic-key-a","status":"active"}"#,
    );
    assert!(snapshot.primary.is_some());
    assert!(snapshot.history_key.unwrap().contains(KEY_A));
}

struct MismatchedCredits;
impl Transport for MismatchedCredits {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        let body = if request.url.contains("/whoami") {
            ORG_USER_A
        } else if request.url.contains("/credits") {
            // Synthetic contradictory metadata: parser does not verify provenance.
            r#"{"org":{"id":"synthetic-other-org"},"credits":{"monthlyCredits":5}}"#
        } else {
            PLAN_A
        };
        Ok(Response {
            status: 200,
            body: body.into(),
        })
    }
}
#[test]
fn billing_response_provenance_is_not_checked_against_whoami() {
    let s = command_code::fetch_with_key(&MismatchedCredits, command_code::DEFAULT_BASE, KEY_A)
        .unwrap();
    assert!(s.primary.is_some());
    assert_eq!(s.history_key, fetch(KEY_A, ORG_USER_A, PLAN_A).history_key);
}

struct PausedHttp {
    started: mpsc::Sender<()>,
    resume: Mutex<mpsc::Receiver<()>>,
}
impl Transport for PausedHttp {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        if request.url.contains("/whoami") {
            assert_eq!(request.bearer, KEY_A);
            self.started.send(()).unwrap();
            self.resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
        }
        FakeHttp {
            identity: ORG_USER_A,
            subscription: PLAN_A,
        }
        .get(request)
    }
}

#[test]
fn credential_change_during_fetch_is_rejected_and_clears_values() {
    let (started_tx, started_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let store = Arc::new(FakeStore(Mutex::new(KEY_A.into())));
    let source = ProviderSource::command_code(
        Arc::new(PausedHttp {
            started: started_tx,
            resume: Mutex::new(resume_rx),
        }),
        store.clone(),
    );
    let history = Arc::new(UsageHistory::new());
    let mut c = Coordinator::new(
        vec![CatalogEntry {
            id: "commandcode".into(),
            ..Default::default()
        }],
        vec![(
            "commandcode".into(),
            Arc::new(source) as Arc<dyn UsageSource>,
        )],
        history.clone(),
        Arc::new(SystemClock::default()),
    )
    .unwrap();
    let events = c.subscribe();
    c.tick();
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    *store.0.lock().unwrap() = KEY_B.into(); // external change, no revision notification
    resume_tx.send(()).unwrap();
    let state = loop {
        match events.recv_timeout(Duration::from_secs(3)).unwrap() {
            Event::StateChanged(view) if !view.providers[0].linked => break view,
            _ => continue,
        }
    };
    assert!(state.providers[0].primary.is_none());
    assert!(state.providers[0].history_key.is_none());
    assert!(!format!("{state:?}").contains(KEY_A));
    assert!(!format!("{state:?}").contains(KEY_B));
    assert_eq!(*store.0.lock().unwrap(), KEY_B);
    assert!(!sample(&history, &state.providers, Utc::now()));
    assert_eq!(history.total_samples(), 0);
    c.shutdown();
}

struct PauseSecond {
    calls: AtomicUsize,
    started: mpsc::Sender<()>,
    resume: Mutex<mpsc::Receiver<()>>,
}
impl Transport for PauseSecond {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        if request.url.contains("/whoami") && self.calls.fetch_add(1, Ordering::SeqCst) == 1 {
            self.started.send(()).unwrap();
            self.resume.lock().unwrap().recv_timeout(Duration::from_secs(3)).unwrap();
        }
        FakeHttp { identity: ORG_USER_A, subscription: PLAN_A }.get(request)
    }
}
fn test_coordinator(source: ProviderSource, history: Arc<UsageHistory>) -> Coordinator {
    Coordinator::new(vec![CatalogEntry { id: "commandcode".into(), ..Default::default() }],
        vec![("commandcode".into(), Arc::new(source))], history, Arc::new(SystemClock::default())).unwrap()
}
fn wait_state(events: &mpsc::Receiver<Event>, predicate: impl Fn(&quotra_app_core::ProviderState) -> bool) -> quotra_runtime::StateView {
    loop {
        if let Event::StateChanged(view) = events.recv_timeout(Duration::from_secs(3)).unwrap() {
            if predicate(&view.providers[0]) { return view; }
        }
    }
}
#[test]
fn in_flight_switch_clears_previous_value_and_allows_later_refresh() {
    let (tx, rx) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    let store = Arc::new(FakeStore(Mutex::new(KEY_A.into())));
    let source = ProviderSource::command_code(Arc::new(PauseSecond { calls: AtomicUsize::new(0), started: tx, resume: Mutex::new(release) }), store.clone());
    let history = Arc::new(UsageHistory::new());
    let mut c = test_coordinator(source, history.clone());
    let events = c.subscribe(); c.tick();
    let first = wait_state(&events, |p| p.primary.is_some());
    assert!(sample(&history, &first.providers, Utc::now()));
    c.request_refresh().unwrap(); c.tick(); rx.recv_timeout(Duration::from_secs(3)).unwrap();
    *store.0.lock().unwrap() = KEY_B.into(); resume.send(()).unwrap();
    let cleared = wait_state(&events, |p| !p.linked);
    assert!(cleared.providers[0].primary.is_none());
    assert!(cleared.providers[0].history_key.is_none());
    assert!(!sample(&history, &cleared.providers, Utc::now()));
    assert_eq!(history.total_samples(), 1);
    assert!(!format!("{cleared:?}").contains(KEY_A));
    assert!(!format!("{cleared:?}").contains(KEY_B));
    c.request_refresh().unwrap(); c.tick();
    wait_state(&events, |p| p.primary.is_some());
    c.shutdown();
}
#[test]
fn between_fetch_switch_clears_before_attempting_new_account() {
    let store = Arc::new(FakeStore(Mutex::new(KEY_A.into())));
    let source = ProviderSource::command_code(Arc::new(FakeHttp { identity: ORG_USER_A, subscription: PLAN_A }), store.clone());
    let mut c = test_coordinator(source, Arc::new(UsageHistory::new()));
    let events = c.subscribe(); c.tick(); wait_state(&events, |p| p.primary.is_some());
    *store.0.lock().unwrap() = KEY_B.into();
    c.request_refresh().unwrap(); c.tick();
    let cleared = wait_state(&events, |p| !p.linked);
    assert!(cleared.providers[0].primary.is_none());
    c.request_refresh().unwrap(); c.tick();
    wait_state(&events, |p| p.primary.is_some());
    c.shutdown();
}
struct SwitchAndFailHttp { calls: AtomicUsize, store: Arc<FakeStore> }
impl Transport for SwitchAndFailHttp {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        if request.url.contains("/whoami") && self.calls.fetch_add(1, Ordering::SeqCst) == 1 {
            *self.store.0.lock().unwrap() = KEY_B.into();
            return Ok(Response { status: 500, body: "synthetic-sensitive-body".into() });
        }
        FakeHttp { identity: ORG_USER_A, subscription: PLAN_A }.get(request)
    }
}
#[test]
fn switch_on_http_failure_still_clears_previous_value() {
    let store = Arc::new(FakeStore(Mutex::new(KEY_A.into())));
    let source = ProviderSource::command_code(Arc::new(SwitchAndFailHttp { calls: AtomicUsize::new(0), store: store.clone() }), store);
    let mut c = test_coordinator(source, Arc::new(UsageHistory::new()));
    let events = c.subscribe(); c.tick(); wait_state(&events, |p| p.primary.is_some());
    c.request_refresh().unwrap(); c.tick();
    let cleared = wait_state(&events, |p| !p.linked);
    assert!(cleared.providers[0].primary.is_none());
    let debug = format!("{cleared:?}");
    assert!(!debug.contains(KEY_A) && !debug.contains(KEY_B) && !debug.contains("synthetic-sensitive-body"));
    c.shutdown();
}
struct PostReadError(AtomicUsize);
impl CredentialStore for PostReadError {
    fn load(&self, _: &str) -> Result<Option<String>, ProviderError> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 3 {
            Err(ProviderError("synthetic-sensitive-store-error".into()))
        } else { Ok(Some(KEY_A.into())) }
    }
    fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> { panic!("unexpected write") }
    fn delete(&self, _: &str) -> Result<(), ProviderError> { panic!("unexpected delete") }
}
#[test]
fn post_fetch_credential_failure_clears_old_value_without_leaking_error() {
    let source = ProviderSource::command_code(Arc::new(FakeHttp { identity: ORG_USER_A, subscription: PLAN_A }), Arc::new(PostReadError(AtomicUsize::new(0))));
    let mut c = test_coordinator(source, Arc::new(UsageHistory::new()));
    let events = c.subscribe(); c.tick(); wait_state(&events, |p| p.primary.is_some());
    c.request_refresh().unwrap(); c.tick();
    let cleared = wait_state(&events, |p| !p.linked);
    assert!(cleared.providers[0].primary.is_none());
    assert!(!format!("{cleared:?}").contains("synthetic-sensitive-store-error"));
    c.shutdown();
}
#[test]
fn command_timeout_clears_previous_and_late_result_is_discarded() {
    let (tx, rx) = mpsc::channel(); let (resume, release) = mpsc::channel();
    let store = Arc::new(FakeStore(Mutex::new(KEY_A.into())));
    let source = ProviderSource::command_code(Arc::new(PauseSecond { calls: AtomicUsize::new(0), started: tx, resume: Mutex::new(release) }), store.clone()).with_timeout(Duration::from_millis(100)).unwrap();
    let mut c = test_coordinator(source, Arc::new(UsageHistory::new()));
    let events = c.subscribe(); c.tick(); wait_state(&events, |p| p.primary.is_some());
    c.request_refresh().unwrap(); c.tick(); rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let cleared = wait_state(&events, |p| !p.linked);
    assert!(cleared.providers[0].primary.is_none());
    *store.0.lock().unwrap() = String::new();
    resume.send(()).unwrap();
    // Wait until a new fetch gets through the shared in-flight gate. This proves
    // the old worker actually finished, without relying on a fixed sleep.
    let end = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        assert!(std::time::Instant::now() < end, "late worker did not finish");
        c.request_refresh().unwrap(); c.tick();
        let event = events.recv_timeout(Duration::from_secs(1)).unwrap();
        if let Event::StateChanged(view) = event {
            assert!(view.providers[0].primary.is_none(), "late value was published");
            if view.providers[0].note == "Command Code API key not connected" { break; }
        }
    }
    assert!(c.state().providers[0].primary.is_none());
    c.shutdown();
}
#[test]
fn change_and_revert_during_fetch_remains_undetectable() {
    let (started, ready) = mpsc::channel(); let (resume, release) = mpsc::channel();
    let store = Arc::new(FakeStore(Mutex::new(KEY_A.into())));
    let source = ProviderSource::command_code(Arc::new(PausedHttp { started, resume: Mutex::new(release) }), store.clone());
    let mut c = test_coordinator(source, Arc::new(UsageHistory::new()));
    let events = c.subscribe(); c.tick(); ready.recv_timeout(Duration::from_secs(3)).unwrap();
    *store.0.lock().unwrap() = KEY_B.into();
    *store.0.lock().unwrap() = KEY_A.into();
    resume.send(()).unwrap();
    assert!(wait_state(&events, |p| p.primary.is_some()).providers[0].primary.is_some());
    c.shutdown();
}
struct SwitchAfterRead { value: Mutex<String>, reads: AtomicUsize }
impl CredentialStore for SwitchAfterRead {
    fn load(&self, _: &str) -> Result<Option<String>, ProviderError> {
        let mut value = self.value.lock().unwrap();
        let observed = value.clone();
        if self.reads.fetch_add(1, Ordering::SeqCst) == 1 { *value = KEY_B.into(); }
        Ok(Some(observed))
    }
    fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> { panic!("unexpected write") }
    fn delete(&self, _: &str) -> Result<(), ProviderError> { panic!("unexpected delete") }
}
#[test]
fn change_immediately_after_final_read_can_still_publish_old_value() {
    let store = Arc::new(SwitchAfterRead { value: Mutex::new(KEY_A.into()), reads: AtomicUsize::new(0) });
    let source = ProviderSource::command_code(Arc::new(FakeHttp { identity: ORG_USER_A, subscription: PLAN_A }), store.clone());
    let mut c = test_coordinator(source, Arc::new(UsageHistory::new()));
    let events = c.subscribe(); c.tick();
    let view = wait_state(&events, |p| p.primary.is_some());
    assert_eq!(*store.value.lock().unwrap(), KEY_B);
    assert!(view.providers[0].primary.is_some());
    c.shutdown();
}

#[test]
fn revision_rejection_requires_explicit_invalidation_and_does_not_guard_later_storage() {
    let snapshot = fetch(KEY_A, ORG_USER_A, PLAN_A);
    let history = UsageHistory::new();
    let store = FakeStore(Mutex::new(KEY_A.into()));
    let mut state = ProviderState::new(
        CatalogEntry {
            id: "commandcode".into(),
            ..Default::default()
        },
        true,
    );
    let revision = state.revision();
    let now = Utc::now();
    state.clear_values(); // caller notified the coordinator before publication
    assert!(!state.apply(revision, snapshot.clone(), now));
    assert!(!sample(&history, &[state.clone()], now));
    assert!(state.apply(state.revision(), snapshot, now));
    // An external credential switch AFTER acceptance is invisible to this API.
    // A subsequent sample will still record the old observation unless the owner clears it.
    *store.0.lock().unwrap() = KEY_B.into();
    assert!(sample(&history, &[state.clone()], now));
    assert_eq!(
        history
            .points(state.history_key(), UsageWindow::Primary)
            .len(),
        1
    );
    assert_eq!(*store.0.lock().unwrap(), KEY_B);
}

#[test]
fn legacy_key_reuses_persisted_series_across_independent_owners_and_instances() {
    let old = fetch(KEY_A, ORG_USER_A, PLAN_A);
    let later = fetch(KEY_B, ORG_USER_B, PLAN_A);
    let old_key = old.history_key.unwrap();
    let later_key = later.history_key.unwrap();
    let history = UsageHistory::new();
    let now = Utc::now();
    history.record(&old_key, UsageWindow::Primary, 0.1, now.fixed_offset());
    let dir = std::path::PathBuf::from(std::env::var_os("TMPDIR").expect("scratch TMPDIR"));
    let test_dir = dir.join(format!("quotra-synthetic-identity-{}", std::process::id()));
    std::fs::create_dir(&test_dir).unwrap();
    let path = test_dir.join("history.json");
    assert!(history.save(&path).is_none());
    // A separate test process, with no credential store, reads the old series
    // under the key derived from its own synthetic response.
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "persistence_child"])
        .env("QUOTRA_SYNTHETIC_HISTORY", &path)
        .output()
        .unwrap();
    assert!(child.status.success(), "synthetic child test failed");
    assert!(String::from_utf8_lossy(&child.stdout).contains("test persistence_child ... ok"));
    let (reloaded, warning) = UsageHistory::load(&path);
    assert!(warning.is_none());
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(test_dir).unwrap();
    reloaded.record(
        &later_key,
        UsageWindow::Primary,
        0.2,
        (now + ChronoDuration::minutes(15)).fixed_offset(),
    );
    assert_eq!(reloaded.points(&later_key, UsageWindow::Primary).len(), 2);
}

#[test]
fn persistence_child() {
    let Some(path) = std::env::var_os("QUOTRA_SYNTHETIC_HISTORY") else {
        return;
    };
    let (history, warning) = UsageHistory::load(path);
    assert!(warning.is_none());
    let snapshot = fetch(KEY_B, ORG_USER_B, PLAN_A);
    assert_eq!(
        history
            .points(
                snapshot.history_key.as_deref().unwrap(),
                UsageWindow::Primary
            )
            .len(),
        1
    );
}

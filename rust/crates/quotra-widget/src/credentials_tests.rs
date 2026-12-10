use super::*;
use quotra_app_core::CatalogEntry;
use quotra_core::UsageHistory;
use quotra_credential_store::{Error as ReadError, Indeterminate, Provider as Target, RawReader};
use quotra_providers::{http::{Request, Response}, ProviderError};
use quotra_runtime::SystemClock;
use std::{collections::HashMap, sync::{mpsc, Mutex}, thread, time::{Duration, Instant}};

#[path = "credentials_worker_tests.rs"]
mod worker_tests;
#[path = "credential_editor_tests.rs"]
mod editor_tests;
#[path = "provider_controller_tests.rs"]
mod controller_tests;

const A: &str = "synthetic-key-a";
const B: &str = "synthetic-key-b";
#[derive(Clone, Default)]
struct Raw(Arc<Mutex<RawState>>);
#[derive(Default)]
struct RawState { values: HashMap<Target, Zeroizing<Vec<u8>>>, failure: u8, writes: usize }
impl RawReader for Raw {
    fn read(&self, p: Target) -> Result<Option<Zeroizing<Vec<u8>>>, ReadError> { Ok(self.0.lock().unwrap().values.get(&p).cloned()) }
}
impl RawStore for Raw {
    fn write(&self, p: Target, blob: &[u8]) -> Result<(), Indeterminate> {
        let mut s = self.0.lock().unwrap(); s.writes += 1;
        if s.failure == 1 { return Err(Indeterminate); }
        s.values.insert(p, Zeroizing::new(blob.to_vec()));
        if s.failure == 2 { Err(Indeterminate) } else { Ok(()) }
    }
    fn delete(&self, p: Target) -> Result<(), Indeterminate> {
        let mut s = self.0.lock().unwrap(); s.writes += 1;
        if s.failure == 1 { return Err(Indeterminate); }
        s.values.remove(&p);
        if s.failure == 2 { Err(Indeterminate) } else { Ok(()) }
    }
}
type Gate = Arc<Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>>;
#[derive(Clone, Default)]
struct Http { gate: Gate }
impl Http {
    fn pause(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered, entered_rx) = mpsc::channel(); let (release, release_rx) = mpsc::channel();
        *self.gate.lock().unwrap() = Some((entered, release_rx)); (entered_rx, release)
    }
}
impl Transport for Http {
    fn get(&self, r: Request<'_>) -> Result<Response, ProviderError> {
        if r.bearer != A && r.bearer != B { return Err(ProviderError("unexpected synthetic input".into())); }
        let gate = self.gate.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            let _ = entered.send(()); release.recv_timeout(Duration::from_secs(5)).map_err(|_| ProviderError("synthetic timeout".into()))?;
        }
        let body = match r.url {
            "https://opencode.ai/zen/go/v1/usage" => if r.bearer == A { r#"{"usage":{"monthly":{"percent":20}}}"# } else { r#"{"usage":{"monthly":{"percent":80}}}"# },
            "https://api.commandcode.ai/alpha/whoami?limits=1" => r#"{"data":{"org":{"id":"test-org"}}}"#,
            "https://api.commandcode.ai/alpha/billing/credits?orgId=test-org" => r#"{"credits":{"monthlyCredits":60}}"#,
            "https://api.commandcode.ai/alpha/billing/subscriptions?orgId=test-org" => r#"{"planId":"individual-pro-v1","status":"active"}"#,
            _ => return Err(ProviderError("unexpected synthetic endpoint".into())),
        };
        Ok(Response { status: 200, body: body.into() })
    }
}
type Mode = CredentialMode<Raw, Http>;
fn setup() -> (Mode, Coordinator, Raw, Http) {
    let raw = Raw::default(); let http = Http::default();
    let mode = Mode::new(raw.clone(), http.clone()).unwrap();
    let catalog = ["commandcode", "opencode-go"].into_iter().map(|id| CatalogEntry { id: id.into(), ..Default::default() }).collect();
    let sources = [Provider::CommandCode, Provider::OpenCode].into_iter().map(|p| (id(p).into(), mode.source(p))).collect();
    let coordinator = Coordinator::new_without_sampling(catalog, sources, Arc::new(SystemClock::default())).unwrap();
    (mode, coordinator, raw, http)
}
fn run(mode: &mut Mode, c: &Coordinator, p: Provider, a: Action, key: Option<&str>) -> Result<bool, Error> {
    let work = mode.begin(c, p, a, key.map(|v| Zeroizing::new(v.to_owned()))).ok().unwrap();
    mode.complete(c, work.run()).unwrap()
}
fn wait(c: &Coordinator, p: Provider, predicate: impl Fn(&quotra_app_core::ProviderState) -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        c.tick();
        if c.state().providers.iter().find(|s| s.catalog.id == id(p)).is_some_and(&predicate) { break; }
        assert!(Instant::now() < end, "synthetic runtime timeout"); thread::sleep(Duration::from_millis(3));
    }
}
#[test]
fn same_instance_connect_fetch_verify_disconnect_both_providers() {
    let (mut mode, mut c, raw, _) = setup();
    for p in [Provider::CommandCode, Provider::OpenCode] {
        assert_eq!(run(&mut mode, &c, p, Action::Connect, Some(A)), Ok(true));
        wait(&c, p, |s| s.primary.is_some());
        let state = c.state(); let provider = state.providers.iter().find(|s| s.catalog.id == id(p)).unwrap();
        assert!(provider.history_key.is_none());
        assert!(!format!("{provider:?}").contains(A));
        assert_eq!(run(&mut mode, &c, p, Action::VerifySaved, None), Ok(true));
        assert_eq!(run(&mut mode, &c, p, Action::Disconnect, None), Ok(true));
        wait(&c, p, |s| !s.linked && s.primary.is_none());
        assert_eq!(run(&mut mode, &c, p, Action::Inspect, None), Ok(false));
    }
    assert_eq!(raw.0.lock().unwrap().writes, 4);
    mode.stop(); c.shutdown();
}
#[test]
fn in_flight_old_fetch_and_intervening_ticks_cannot_publish_during_mutation() {
    let (mut mode, mut c, _, http) = setup(); let p = Provider::OpenCode;
    assert_eq!(run(&mut mode, &c, p, Action::Connect, Some(A)), Ok(true));
    wait(&c, p, |s| s.primary.as_ref().is_some_and(|v| (v.used - 0.20).abs() < 1e-9));
    let (entered, release) = http.pause();
    c.request_refresh().unwrap(); c.tick(); entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let work = mode.begin(&c, p, Action::Connect, Some(Zeroizing::new(B.to_owned()))).ok().unwrap();
    for _ in 0..10 { c.tick(); assert!(c.state().providers.iter().find(|s| s.catalog.id == id(p)).unwrap().primary.is_none()); }
    let result = thread::spawn(move || work.run()).join().unwrap();
    assert_eq!(mode.complete(&c, result), Some(Ok(true)));
    release.send(()).unwrap();
    wait(&c, p, |s| s.primary.as_ref().is_some_and(|v| (v.used - 0.80).abs() < 1e-9));
    mode.stop(); c.shutdown();
}
#[test]
fn old_fetch_finishing_while_verification_is_blocked_stays_invalidated() {
    let (mut mode, mut c, _, http) = setup(); let p = Provider::OpenCode;
    assert_eq!(run(&mut mode, &c, p, Action::Connect, Some(A)), Ok(true));
    wait(&c, p, |s| s.primary.is_some());
    struct NotifyingSource { inner: Arc<dyn UsageSource>, done: mpsc::Sender<()> }
    impl UsageSource for NotifyingSource {
        fn fetch(&self, cancel: &quotra_runtime::CancellationToken) -> Result<quotra_providers::ProviderSnapshot, quotra_runtime::FetchError> {
            let result = self.inner.fetch(cancel);
            let _ = self.done.send(());
            result
        }
    }
    let (done, done_rx) = mpsc::channel();
    c.set_source(id(p), Some(Arc::new(NotifyingSource { inner: mode.source(p), done }))).unwrap();
    let (old_entered, old_release) = http.pause();
    c.tick(); old_entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let work = mode.begin(&c, p, Action::Connect, Some(Zeroizing::new(B.into()))).ok().unwrap();
    let (new_entered, new_release) = http.pause();
    let worker = thread::spawn(move || work.run());
    new_entered.recv_timeout(Duration::from_secs(5)).unwrap();
    old_release.send(()).unwrap();
    done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    for _ in 0..30 {
        c.tick();
        let state = c.state(); let provider = state.providers.iter().find(|s| s.catalog.id == id(p)).unwrap();
        assert!(!provider.linked && provider.primary.is_none());
        thread::sleep(Duration::from_millis(3));
    }
    new_release.send(()).unwrap();
    assert_eq!(mode.complete(&c, worker.join().unwrap()), Some(Ok(true)));
    wait(&c, p, |s| s.primary.as_ref().is_some_and(|v| (v.used - 0.80).abs() < 1e-9));
    mode.stop(); c.shutdown();
}
#[test]
fn indeterminate_before_and_after_write_never_imply_old_key_and_are_refetched() {
    for failure in [1, 2] {
        let (mut mode, mut c, raw, _) = setup(); let p = Provider::OpenCode;
        assert_eq!(run(&mut mode, &c, p, Action::Connect, Some(A)), Ok(true));
        wait(&c, p, |s| s.primary.is_some());
        raw.0.lock().unwrap().failure = failure;
        assert_eq!(run(&mut mode, &c, p, Action::Connect, Some(B)), Err(Error::Indeterminate));
        let expected = if failure == 1 { 0.20 } else { 0.80 };
        wait(&c, p, |s| s.primary.as_ref().is_some_and(|v| (v.used - expected).abs() < 1e-9));
        assert_eq!(raw.0.lock().unwrap().writes, 2);
        mode.stop(); c.shutdown();
    }
}
#[test]
fn indeterminate_delete_is_not_retried_and_refreshes_observed_store() {
    for failure in [1, 2] {
        let (mut mode, mut c, raw, _) = setup(); let p = Provider::OpenCode;
        assert_eq!(run(&mut mode, &c, p, Action::Connect, Some(A)), Ok(true));
        wait(&c, p, |s| s.primary.is_some());
        raw.0.lock().unwrap().failure = failure;
        assert_eq!(run(&mut mode, &c, p, Action::Disconnect, None), Err(Error::Indeterminate));
        if failure == 1 { wait(&c, p, |s| s.primary.is_some()); }
        else { wait(&c, p, |s| !s.linked && s.primary.is_none()); }
        assert_eq!(run(&mut mode, &c, p, Action::Inspect, None), Ok(failure == 1));
        assert_eq!(raw.0.lock().unwrap().writes, 2);
        mode.stop(); c.shutdown();
    }
}
#[test]
fn close_invalidates_work_not_started_and_does_not_mutate_store() {
    let (mut mode, mut c, raw, _) = setup(); let p = Provider::OpenCode;
    let work = mode.begin(&c, p, Action::Connect, Some(Zeroizing::new(A.into()))).ok().unwrap();
    mode.stop();
    let done = thread::spawn(move || work.run()).join().unwrap();
    assert_eq!(mode.complete(&c, done), None);
    assert_eq!(raw.0.lock().unwrap().writes, 0);
    c.shutdown();
}
#[test]
fn stop_during_candidate_verification_prevents_late_save_and_publication() {
    let (mut mode, mut c, raw, http) = setup();
    let p = Provider::OpenCode;
    let (entered, release) = http.pause();
    let work = mode.begin(&c, p, Action::Connect, Some(Zeroizing::new(A.into()))).ok().unwrap();
    let worker = thread::spawn(move || work.run());
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(mode.begin(&c, p, Action::Disconnect, None).is_err());
    mode.stop();
    release.send(()).unwrap();
    assert_eq!(mode.complete(&c, worker.join().unwrap()), None);
    assert_eq!(raw.0.lock().unwrap().writes, 0);
    c.tick();
    assert!(!c.state().providers.iter().find(|s| s.catalog.id == id(p)).unwrap().linked);
    c.shutdown();
}

#[test]
fn racing_provider_actions_are_serialized_until_ui_completion() {
    let (mut mode, mut c, raw, http) = setup();
    let p = Provider::OpenCode;
    let (entered, release) = http.pause();
    let work = mode.begin(&c, p, Action::Connect, Some(Zeroizing::new(A.into()))).ok().unwrap();
    let worker = thread::spawn(move || work.run());
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    for action in [Action::Disconnect, Action::VerifySaved, Action::Inspect] {
        assert!(mode.begin(&c, p, action, None).is_err());
    }
    release.send(()).unwrap();
    let completion = worker.join().unwrap();
    // Worker completion alone does not allow another action; UI must publish it.
    assert!(mode.begin(&c, p, Action::Disconnect, None).is_err());
    assert_eq!(mode.complete(&c, completion), Some(Ok(true)));
    assert_eq!(run(&mut mode, &c, p, Action::Disconnect, None), Ok(true));
    assert_eq!(raw.0.lock().unwrap().writes, 2);
    mode.stop(); c.shutdown();
}
#[test]
fn blocked_store_exposes_shutdown_limit_without_reporting_success() {
    #[derive(Clone)]
    struct BlockingRaw { inner: Raw, gate: Gate }
    impl RawReader for BlockingRaw {
        fn read(&self, p: Target) -> Result<Option<Zeroizing<Vec<u8>>>, ReadError> { self.inner.read(p) }
    }
    impl RawStore for BlockingRaw {
        fn write(&self, p: Target, blob: &[u8]) -> Result<(), Indeterminate> {
            let gate = self.gate.lock().unwrap().take();
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                release.recv_timeout(Duration::from_secs(5)).map_err(|_| Indeterminate)?;
            }
            self.inner.write(p, blob)
        }
        fn delete(&self, p: Target) -> Result<(), Indeterminate> { self.inner.delete(p) }
    }
    let raw = Raw::default();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let gate = Arc::new(Mutex::new(Some((entered_tx, release_rx))));
    let blocking = BlockingRaw { inner: raw.clone(), gate };
    let (stopping_tx, stopping_rx) = mpsc::channel();
    let (stopped_tx, stopped_rx) = mpsc::channel();
    let ui = thread::spawn(move || {
        let mut mode = CredentialMode::new(blocking, Http::default()).unwrap();
        let catalog = ["commandcode", "opencode-go"].into_iter().map(|id| CatalogEntry { id: id.into(), ..Default::default() }).collect();
        let sources = [Provider::CommandCode, Provider::OpenCode].into_iter().map(|p| (id(p).into(), mode.source(p))).collect();
        let mut coordinator = Coordinator::new(catalog, sources, Arc::new(UsageHistory::new()), Arc::new(SystemClock::default())).unwrap();
        let work = mode.begin(&coordinator, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).ok().unwrap();
        let worker = thread::spawn(move || work.run());
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        stopping_tx.send(()).unwrap();
        // Preserve the regression probe: directly invalidating the underlying
        // settings still blocks, so the widget must never do that on shutdown.
        mode.integration.settings().invalidate(Provider::OpenCode).unwrap();
        mode.stop();
        assert_eq!(mode.complete(&coordinator, worker.join().unwrap()), None);
        coordinator.shutdown();
        stopped_tx.send(()).unwrap();
    });
    stopping_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(stopped_rx.recv_timeout(Duration::from_millis(100)).is_err());
    release_tx.send(()).unwrap();
    stopped_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    ui.join().unwrap();
    // An already-entered write can complete even though shutdown was requested.
    assert_eq!(raw.0.lock().unwrap().writes, 1);
}
#[test]
fn dropped_or_stale_completion_stays_suspended_and_stop_blocks_publication() {
    let (mut mode, mut c, _, _) = setup(); let p = Provider::OpenCode;
    let work = mode.begin(&c, p, Action::Connect, Some(Zeroizing::new(A.into()))).ok().unwrap();
    let completion = work.run();
    assert!(mode.begin(&c, p, Action::Inspect, None).is_err());
    drop(completion); // dispatcher dropped callback: never reinstall or infer outcome
    for _ in 0..10 { c.tick(); }
    let s = c.state(); assert!(!s.providers.iter().find(|s| s.catalog.id == id(p)).unwrap().linked);
    assert!(mode.begin(&c, p, Action::Disconnect, None).is_err());
    let work = mode.begin(&c, Provider::CommandCode, Action::Inspect, None).ok().unwrap();
    let completion = work.run(); mode.stop();
    assert_eq!(mode.complete(&c, completion), None);
    assert!(mode.begin(&c, p, Action::Inspect, None).is_err());
    c.shutdown();
}

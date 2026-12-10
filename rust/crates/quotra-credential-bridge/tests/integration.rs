use quotra_app_core::CatalogEntry;
use quotra_core::UsageHistory;
use quotra_credential_bridge::Integration;
use quotra_credential_store::{
    Error as ReadError, Indeterminate, Provider as Target, RawReader, RawStore,
};
use quotra_provider_settings::{Action, Error, Provider};
use quotra_providers::{
    auth::{CredentialStore, COMMAND_CODE_RESOURCE, OPENCODE_RESOURCE},
    http::{Request, Response, Transport},
    ProviderError,
};
use quotra_runtime::{Coordinator, Event, StateView, SystemClock, UsageSource};
use std::{
    collections::HashMap,
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const KEY_CC: &str = "synthetic-command-key";
const KEY_OC: &str = "synthetic-open-key";
const SENTINEL: &[u8] = b"synthetic-original-untouched";
const ORIGINAL_CC: &str = "Quotra.CommandCode";
const ORIGINAL_OC: &str = "Quotra.OpenCodeGo";

#[derive(Clone, Copy, Default)]
enum Failure {
    #[default]
    None,
    Before,
    After,
}
#[derive(Default)]
struct State {
    values: HashMap<String, Zeroizing<Vec<u8>>>,
    events: Vec<(&'static str, &'static str)>,
    failure: Failure,
    fail_read: bool,
}
#[derive(Clone, Default)]
struct Raw(Arc<Mutex<State>>);
impl Raw {
    fn with_originals() -> Self {
        let raw = Self::default();
        for name in [ORIGINAL_CC, ORIGINAL_OC, "other.resource"] {
            raw.0
                .lock()
                .unwrap()
                .values
                .insert(name.into(), Zeroizing::new(SENTINEL.to_vec()));
        }
        raw
    }
    fn assert_isolated(&self) {
        let s = self.0.lock().unwrap();
        for name in [ORIGINAL_CC, ORIGINAL_OC, "other.resource"] {
            assert!(s.values.get(name).is_some_and(|v| v.as_slice() == SENTINEL));
        }
        assert!(s.events.iter().all(|(_, name)| [
            Target::CommandCode.target(),
            Target::OpenCodeGo.target()
        ]
        .contains(name)));
    }
}
impl RawReader for Raw {
    fn read(&self, p: Target) -> Result<Option<Zeroizing<Vec<u8>>>, ReadError> {
        let mut s = self.0.lock().unwrap();
        s.events.push(("read", p.target()));
        if s.fail_read {
            Err(ReadError::Unavailable)
        } else {
            Ok(s.values.get(p.target()).cloned())
        }
    }
}
impl RawStore for Raw {
    fn write(&self, p: Target, value: &[u8]) -> Result<(), Indeterminate> {
        let mut s = self.0.lock().unwrap();
        s.events.push(("write", p.target()));
        if matches!(s.failure, Failure::Before) {
            return Err(Indeterminate);
        }
        s.values
            .insert(p.target().into(), Zeroizing::new(value.to_vec()));
        if matches!(s.failure, Failure::After) {
            Err(Indeterminate)
        } else {
            Ok(())
        }
    }
    fn delete(&self, p: Target) -> Result<(), Indeterminate> {
        let mut s = self.0.lock().unwrap();
        s.events.push(("delete", p.target()));
        if matches!(s.failure, Failure::Before) {
            return Err(Indeterminate);
        }
        s.values.remove(p.target());
        if matches!(s.failure, Failure::After) {
            Err(Indeterminate)
        } else {
            Ok(())
        }
    }
}
type Gate = Arc<Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>>;
#[derive(Clone, Default)]
struct Http {
    calls: Arc<Mutex<Vec<&'static str>>>,
    bad: Arc<Mutex<bool>>,
    gate: Gate,
}
impl Http {
    fn pause_next(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered, entry_rx) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        *self.gate.lock().unwrap() = Some((entered, wait));
        (entry_rx, release)
    }
}
impl Transport for Http {
    fn get(&self, r: Request<'_>) -> Result<Response, ProviderError> {
        let (route, key, body) = match r.url {
            "https://api.commandcode.ai/alpha/whoami?limits=1" => {
                ("identity", KEY_CC, r#"{"data":{"org":{"id":"test-org"}}}"#)
            }
            "https://api.commandcode.ai/alpha/billing/credits?orgId=test-org" => {
                ("credits", KEY_CC, r#"{"credits":{"monthlyCredits":60}}"#)
            }
            "https://api.commandcode.ai/alpha/billing/subscriptions?orgId=test-org" => (
                "subscription",
                KEY_CC,
                r#"{"planId":"individual-pro-v1","status":"active"}"#,
            ),
            "https://opencode.ai/zen/go/v1/usage" => (
                "opencode",
                KEY_OC,
                r#"{"usage":{"monthly":{"percent":35}}}"#,
            ),
            _ => panic!("unexpected endpoint"),
        };
        assert!(r.bearer == key, "unexpected synthetic credential");
        self.calls.lock().unwrap().push(route);
        let gate = self.gate.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            entered.send(()).unwrap();
            release.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        Ok(Response {
            status: if *self.bad.lock().unwrap() { 401 } else { 200 },
            body: body.into(),
        })
    }
}
type Bridge = Integration<Raw, Http>;
fn setup() -> (Arc<Bridge>, Raw, Http) {
    let raw = Raw::with_originals();
    let http = Http::default();
    (
        Arc::new(Integration::new(raw.clone(), http.clone())),
        raw,
        http,
    )
}
fn connect(b: &Bridge, provider: Provider, key: &str) -> Result<(), Error> {
    let ticket = b.settings().begin(provider, Action::Connect).unwrap();
    b.settings().connect(&ticket, key.into())
}
fn disconnect(b: &Bridge, provider: Provider) -> Result<(), Error> {
    let ticket = b.settings().begin(provider, Action::Disconnect).unwrap();
    b.settings().disconnect(&ticket)
}
fn inspect(b: &Bridge, provider: Provider) -> Result<bool, Error> {
    let ticket = b.settings().begin(provider, Action::Inspect).unwrap();
    b.settings().inspect(&ticket)
}
fn coordinator(id: &str, source: impl UsageSource) -> Coordinator {
    Coordinator::new(
        vec![CatalogEntry {
            id: id.into(),
            ..Default::default()
        }],
        vec![(id.into(), Arc::new(source))],
        Arc::new(UsageHistory::new()),
        Arc::new(SystemClock::default()),
    )
    .unwrap()
}
fn assert_usage_presence(b: &Bridge, provider: Provider, present: bool) {
    let (id, source) = if provider == Provider::CommandCode {
        ("commandcode", b.command_code_source())
    } else {
        ("opencode-go", b.opencode_source())
    };
    let mut c = coordinator(id, source);
    let rx = c.subscribe();
    c.tick();
    wait(&rx, |s| {
        if present {
            s.providers[0].primary.is_some()
        } else if provider == Provider::CommandCode {
            !s.providers[0].linked
        } else {
            s.providers[0].updated_at.is_some() && s.providers[0].primary.is_none()
        }
    });
    c.shutdown();
}
fn wait(rx: &mpsc::Receiver<Event>, predicate: impl Fn(&StateView) -> bool) -> StateView {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Event::StateChanged(view) = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .expect("event timeout")
        {
            if predicate(&view) {
                return view;
            }
        }
    }
}

#[test]
fn verified_connect_usage_and_disconnect_share_exact_backend_for_both_providers() {
    for (provider, key, resource, id) in [
        (
            Provider::CommandCode,
            KEY_CC,
            COMMAND_CODE_RESOURCE,
            "commandcode",
        ),
        (Provider::OpenCode, KEY_OC, OPENCODE_RESOURCE, "opencode-go"),
    ] {
        let (b, raw, http) = setup();
        assert!(raw.0.lock().unwrap().events.is_empty());
        assert_eq!(connect(&b, provider, key), Ok(()));
        assert!(b
            .credentials()
            .load(resource)
            .unwrap()
            .is_some_and(|value| value == key));
        let ticket = b.settings().begin(provider, Action::VerifySaved).unwrap();
        assert_eq!(b.settings().verify_saved(&ticket), Ok(()));
        let source = if provider == Provider::CommandCode {
            b.command_code_source()
        } else {
            b.opencode_source()
        };
        let mut c = coordinator(id, source);
        let rx = c.subscribe();
        c.tick();
        let state = wait(&rx, |s| s.providers[0].primary.is_some());
        let used = state.providers[0].primary.as_ref().unwrap().used;
        assert!(
            (used
                - if provider == Provider::CommandCode {
                    0.25
                } else {
                    0.35
                })
            .abs()
                < 1e-9
        );
        assert_eq!(disconnect(&b, provider), Ok(()));
        c.clear_values(id).unwrap();
        c.tick();
        wait(&rx, |s| {
            s.providers[0].primary.is_none()
                && if provider == Provider::CommandCode {
                    !s.providers[0].linked
                } else {
                    s.providers[0].updated_at.is_some()
                }
        });
        assert!(b.credentials().load(resource).unwrap().is_none());
        let calls = http.calls.lock().unwrap().len();
        assert_eq!(
            calls,
            if provider == Provider::CommandCode {
                9
            } else {
                3
            }
        );
        c.shutdown();
        let expected = if provider == Provider::CommandCode {
            "QuotraRust.v1.CommandCode.api-key"
        } else {
            "QuotraRust.v1.OpenCodeGo.api-key"
        };
        assert!(raw
            .0
            .lock()
            .unwrap()
            .events
            .iter()
            .all(|(_, name)| *name == expected));
        raw.assert_isolated();
    }
}

#[test]
fn exact_mapping_read_only_and_missing_vs_read_failure_and_corruption() {
    assert_eq!(
        Target::CommandCode.target(),
        "QuotraRust.v1.CommandCode.api-key"
    );
    assert_eq!(
        Target::OpenCodeGo.target(),
        "QuotraRust.v1.OpenCodeGo.api-key"
    );
    let (b, raw, http) = setup();
    for name in [
        "",
        "quotra.commandcode",
        " Quotra.CommandCode",
        "Quotra.CommandCode ",
        "Quotra.OpenCode",
        "QuotraRust.v1.CommandCode.api-key",
        "other.resource",
    ] {
        assert!(b.credentials().load(name).is_err());
        assert!(b.credentials().save(name, KEY_CC).is_err());
        assert!(b.credentials().delete(name).is_err());
    }
    for name in [COMMAND_CODE_RESOURCE, OPENCODE_RESOURCE] {
        assert!(b.credentials().save(name, KEY_CC).is_err());
        assert!(b.credentials().delete(name).is_err());
    }
    assert!(raw.0.lock().unwrap().events.is_empty());
    assert!(b
        .credentials()
        .load(COMMAND_CODE_RESOURCE)
        .unwrap()
        .is_none());
    assert!(b.credentials().load(OPENCODE_RESOURCE).unwrap().is_none());
    raw.0.lock().unwrap().fail_read = true;
    for name in [COMMAND_CODE_RESOURCE, OPENCODE_RESOURCE] {
        assert!(b.credentials().load(name).is_err());
    }
    for p in [Provider::CommandCode, Provider::OpenCode] {
        assert_eq!(inspect(&b, p), Err(Error::StorageFailed));
    }
    raw.0.lock().unwrap().fail_read = false;
    raw.0.lock().unwrap().values.insert(
        Target::CommandCode.target().into(),
        Zeroizing::new(b"corrupt".to_vec()),
    );
    assert!(b.credentials().load(COMMAND_CODE_RESOURCE).is_err());
    assert!(b.credentials().load(OPENCODE_RESOURCE).unwrap().is_none());
    assert!(http.calls.lock().unwrap().is_empty());
    // Actual sources must not turn failed reads into missing credentials.
    raw.0.lock().unwrap().fail_read = true;
    for (id, source) in [
        ("commandcode", b.command_code_source()),
        ("opencode-go", b.opencode_source()),
    ] {
        let mut c = coordinator(id, source);
        let rx = c.subscribe();
        c.tick();
        let state = wait(&rx, |s| {
            if id == "commandcode" {
                s.providers[0].note == "Command Code credential unavailable"
            } else {
                s.providers[0].error.is_some()
            }
        });
        assert!(state.providers[0].primary.is_none());
        c.shutdown();
    }
    assert!(http.calls.lock().unwrap().is_empty());
    raw.assert_isolated();
}

#[test]
fn failed_verification_and_indeterminate_writes_and_deletes_never_assume_outcome() {
    for provider in [Provider::CommandCode, Provider::OpenCode] {
        let key = if provider == Provider::CommandCode {
            KEY_CC
        } else {
            KEY_OC
        };
        let (b, raw, http) = setup();
        *http.bad.lock().unwrap() = true;
        assert_eq!(connect(&b, provider, key), Err(Error::VerificationFailed));
        assert!(raw.0.lock().unwrap().events.is_empty());
        *http.bad.lock().unwrap() = false;
        for failure in [Failure::Before, Failure::After] {
            raw.0.lock().unwrap().failure = failure;
            assert_eq!(connect(&b, provider, key), Err(Error::Indeterminate));
            assert_eq!(inspect(&b, provider), Ok(matches!(failure, Failure::After)));
            // Readback and subsequent usage must reflect reality, not the failed write result.
            let resource = if provider == Provider::CommandCode {
                COMMAND_CODE_RESOURCE
            } else {
                OPENCODE_RESOURCE
            };
            assert_eq!(
                b.credentials().load(resource).unwrap().is_some(),
                matches!(failure, Failure::After)
            );
            assert_usage_presence(&b, provider, matches!(failure, Failure::After));
            raw.0.lock().unwrap().failure = Failure::None;
            if matches!(failure, Failure::Before) {
                assert_eq!(connect(&b, provider, key), Ok(()));
            }
            raw.0.lock().unwrap().failure = failure;
            assert_eq!(disconnect(&b, provider), Err(Error::Indeterminate));
            assert_eq!(
                inspect(&b, provider),
                Ok(matches!(failure, Failure::Before))
            );
            raw.0.lock().unwrap().failure = Failure::None;
            if matches!(failure, Failure::Before) {
                assert_eq!(disconnect(&b, provider), Ok(()));
            }
        }
        raw.assert_isolated();
    }
}

#[test]
fn stale_inflight_connect_cannot_repopulate_after_disconnect() {
    for (provider, key) in [
        (Provider::CommandCode, KEY_CC),
        (Provider::OpenCode, KEY_OC),
    ] {
        let (b, raw, http) = setup();
        let (entered, release) = http.pause_next();
        let ticket = b.settings().begin(provider, Action::Connect).unwrap();
        let worker = {
            let b = b.clone();
            let ticket = ticket.clone();
            thread::spawn(move || b.settings().connect(&ticket, key.into()))
        };
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(disconnect(&b, provider), Ok(()));
        release.send(()).unwrap();
        assert_eq!(worker.join().unwrap(), Err(Error::Stale));
        assert!(!b.settings().is_current(&ticket));
        assert_eq!(inspect(&b, provider), Ok(false));
        assert!(!raw
            .0
            .lock()
            .unwrap()
            .events
            .iter()
            .any(|(kind, _)| *kind == "write"));
        raw.assert_isolated();
    }
}

#[test]
fn command_code_source_rechecks_a_disconnect_during_fetch() {
    let (b, raw, http) = setup();
    assert_eq!(connect(&b, Provider::CommandCode, KEY_CC), Ok(()));
    let mut c = coordinator("commandcode", b.command_code_source());
    let rx = c.subscribe();
    let (entered, release) = http.pause_next();
    c.tick();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(disconnect(&b, Provider::CommandCode), Ok(()));
    release.send(()).unwrap();
    let state = wait(&rx, |s| {
        s.providers[0].note == "Command Code credential changed or unavailable"
    });
    assert!(!state.providers[0].linked && state.providers[0].primary.is_none());
    c.shutdown();
    raw.assert_isolated();
}

#[test]
fn coordinator_invalidation_suppresses_stale_opencode_result_after_disconnect() {
    let (b, raw, http) = setup();
    assert_eq!(connect(&b, Provider::OpenCode, KEY_OC), Ok(()));
    let mut c = coordinator("opencode-go", b.opencode_source());
    let rx = c.subscribe();
    let (entered, release) = http.pause_next();
    c.tick();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    // Same serialized UI event: invalidate outstanding result before the mutation.
    c.clear_values("opencode-go").unwrap();
    assert_eq!(disconnect(&b, Provider::OpenCode), Ok(()));
    release.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        c.tick();
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(Event::StateChanged(v)) => {
                assert!(v.providers[0].primary.is_none(), "stale usage published");
                if v.providers[0].updated_at.is_some() {
                    break;
                }
            }
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => panic!("event stream closed"),
        }
        assert!(Instant::now() < end, "refresh timeout");
    }
    c.shutdown();
    raw.assert_isolated();
}

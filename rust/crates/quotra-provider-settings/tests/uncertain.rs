use quotra_credential_store::{
    Error as ReadError, Indeterminate, Provider as Target, RawReader, RawStore, MAGIC,
    MAX_BLOB_BYTES,
};
use quotra_provider_settings::{Action, Error, Provider, UncertainSettings};
use quotra_providers::{
    http::{Request, Response, Transport},
    ProviderError,
};
use std::{
    collections::HashMap,
    sync::{mpsc, Arc, Mutex},
    thread,
};
use zeroize::Zeroizing;

const OLD: &str = "synthetic-old";
const NEW: &str = "synthetic-new";
const OTHER: &str = "synthetic-external";
const OPEN: &str = r#"{"usage":{"monthly":{"percent":30}}}"#;

#[derive(Clone, Copy, Default)]
enum Failure {
    #[default]
    None,
    Before,
    After,
}
#[derive(Default)]
struct State {
    map: HashMap<Target, Zeroizing<Vec<u8>>>,
    failure: Failure,
    reads: usize,
    writes: usize,
    deletes: usize,
    fail_read: bool,
}
#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);
impl Fake {
    fn seed(&self, p: Target, value: &str) {
        let mut blob = Zeroizing::new(MAGIC.to_vec());
        blob.extend_from_slice(value.as_bytes());
        self.0.lock().unwrap().map.insert(p, blob);
    }
    fn value(&self, p: Target) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .map
            .get(&p)
            .map(|v| String::from_utf8(v[MAGIC.len()..].to_vec()).unwrap())
    }
}
impl RawReader for Fake {
    fn read(&self, p: Target) -> Result<Option<Zeroizing<Vec<u8>>>, ReadError> {
        let mut s = self.0.lock().unwrap();
        s.reads += 1;
        if s.fail_read {
            Err(ReadError::Unavailable)
        } else {
            Ok(s.map.get(&p).cloned())
        }
    }
}
impl RawStore for Fake {
    fn write(&self, p: Target, blob: &[u8]) -> Result<(), Indeterminate> {
        let mut s = self.0.lock().unwrap();
        s.writes += 1;
        if matches!(s.failure, Failure::Before) {
            return Err(Indeterminate);
        }
        s.map.insert(p, Zeroizing::new(blob.to_vec()));
        if matches!(s.failure, Failure::After) {
            return Err(Indeterminate);
        }
        Ok(())
    }
    fn delete(&self, p: Target) -> Result<(), Indeterminate> {
        let mut s = self.0.lock().unwrap();
        s.deletes += 1;
        if matches!(s.failure, Failure::Before) {
            return Err(Indeterminate);
        }
        s.map.remove(&p);
        if matches!(s.failure, Failure::After) {
            return Err(Indeterminate);
        }
        Ok(())
    }
}
type Gate = Arc<Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>>;
#[derive(Clone)]
struct Http {
    requests: Arc<Mutex<Vec<(String, String)>>>,
    status: u16,
    body: &'static str,
    gate: Gate,
}
impl Default for Http {
    fn default() -> Self {
        Self {
            requests: Default::default(),
            status: 200,
            body: OPEN,
            gate: Default::default(),
        }
    }
}
impl Transport for Http {
    fn get(&self, r: Request<'_>) -> Result<Response, ProviderError> {
        self.requests
            .lock()
            .unwrap()
            .push((r.url.to_owned(), r.bearer.to_owned()));
        if let Some((entered, release)) = self.gate.lock().unwrap().take() {
            entered.send(()).unwrap();
            release.recv().unwrap();
        }
        Ok(Response {
            status: self.status,
            body: self.body.into(),
        })
    }
}
type Backend = UncertainSettings<Fake, Http>;
fn setup() -> (Arc<Backend>, Fake, Http) {
    let raw = Fake::default();
    let http = Http::default();
    (Arc::new(Backend::new(raw.clone(), http.clone())), raw, http)
}
fn run_connect(b: &Backend, key: &str) -> Result<(), Error> {
    let t = b.begin(Provider::OpenCode, Action::Connect).unwrap();
    b.connect(&t, key.into())
}
fn run_disconnect(b: &Backend) -> Result<(), Error> {
    let t = b.begin(Provider::OpenCode, Action::Disconnect).unwrap();
    b.disconnect(&t)
}
fn inspect(b: &Backend) -> Result<bool, Error> {
    let t = b.begin(Provider::OpenCode, Action::Inspect).unwrap();
    b.inspect(&t)
}

#[test]
fn explicit_actions_validate_verify_and_write_only_rust_targets() {
    let (b, raw, http) = setup();
    assert_eq!(raw.0.lock().unwrap().reads, 0);
    raw.seed(Target::CommandCode, OTHER);
    assert_eq!(run_connect(&b, " bad\nkey"), Err(Error::InvalidKey));
    assert_eq!(
        run_connect(&b, &"x".repeat(MAX_BLOB_BYTES)),
        Err(Error::InvalidKey)
    );
    assert!(http.requests.lock().unwrap().is_empty());
    assert_eq!(run_connect(&b, &format!(" {NEW} ")), Ok(()));
    assert_eq!(raw.value(Target::OpenCodeGo).as_deref(), Some(NEW));
    assert_eq!(raw.value(Target::CommandCode).as_deref(), Some(OTHER));
    assert_eq!(
        &*http.requests.lock().unwrap(),
        &[(
            "https://opencode.ai/zen/go/v1/usage".to_owned(),
            NEW.to_owned()
        )]
    );
    assert_eq!(inspect(&b), Ok(true));
    let t = b.begin(Provider::OpenCode, Action::VerifySaved).unwrap();
    assert_eq!(b.verify_saved(&t), Ok(()));
    assert_eq!(run_disconnect(&b), Ok(()));
    assert_eq!(inspect(&b), Ok(false));
    let s = raw.0.lock().unwrap();
    assert_eq!((s.writes, s.deletes), (1, 1));
}

#[test]
fn failed_verification_never_mutates_and_redacts() {
    for (status, body) in [(401, NEW), (302, NEW), (200, NEW)] {
        let raw = Fake::default();
        raw.seed(Target::OpenCodeGo, OLD);
        let http = Http {
            status,
            body,
            ..Default::default()
        };
        let b = Backend::new(raw.clone(), http);
        let e = run_connect(&b, NEW).unwrap_err();
        assert_eq!(e, Error::VerificationFailed);
        assert!(!format!("{e:?} {e}").contains(NEW));
        let s = raw.0.lock().unwrap();
        assert_eq!((s.reads, s.writes, s.deletes), (0, 0, 0));
        drop(s);
        assert_eq!(raw.value(Target::OpenCodeGo).as_deref(), Some(OLD));
    }
}

#[test]
fn before_and_after_errors_report_same_unknown_and_inspect_without_rollback() {
    for failure in [Failure::Before, Failure::After] {
        let (b, raw, _) = setup();
        raw.seed(Target::OpenCodeGo, OLD);
        raw.0.lock().unwrap().failure = failure;
        let err = run_connect(&b, NEW).unwrap_err();
        assert_eq!(err, Error::Indeterminate);
        assert!(err.to_string().contains("Recheck"));
        assert!(!format!("{err:?} {err}").contains(NEW));
        assert_eq!(inspect(&b), Ok(true));
        assert_eq!(
            raw.value(Target::OpenCodeGo).as_deref(),
            Some(if matches!(failure, Failure::Before) {
                OLD
            } else {
                NEW
            })
        );
        assert_eq!(run_disconnect(&b), Err(Error::Indeterminate));
        assert_eq!(inspect(&b), Ok(matches!(failure, Failure::Before)));
        let s = raw.0.lock().unwrap();
        assert_eq!((s.writes, s.deletes), (1, 1));
    }
}

#[test]
fn reads_fail_closed_and_delete_never_guesses_absence() {
    let (b, raw, _) = setup();
    raw.0.lock().unwrap().fail_read = true;
    assert_eq!(inspect(&b), Err(Error::StorageFailed));
    let t = b.begin(Provider::OpenCode, Action::VerifySaved).unwrap();
    assert_eq!(b.verify_saved(&t), Err(Error::StorageFailed));
    assert_eq!(raw.0.lock().unwrap().deletes, 0);
}

#[test]
fn stale_connect_cannot_commit_and_ticket_is_single_use() {
    let (b, raw, http) = setup();
    raw.seed(Target::OpenCodeGo, OLD);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *http.gate.lock().unwrap() = Some((entered_tx, release_rx));
    let t = b.begin(Provider::OpenCode, Action::Connect).unwrap();
    let worker = {
        let b = b.clone();
        let t = t.clone();
        thread::spawn(move || b.connect(&t, NEW.into()))
    };
    entered_rx.recv().unwrap();
    assert_eq!(run_disconnect(&b), Ok(()));
    release_tx.send(()).unwrap();
    assert_eq!(worker.join().unwrap(), Err(Error::Stale));
    assert!(!b.is_current(&t));
    assert_eq!(raw.value(Target::OpenCodeGo), None);
    assert_eq!(raw.0.lock().unwrap().writes, 0);
    let t = b.begin(Provider::OpenCode, Action::Inspect).unwrap();
    assert_eq!(b.inspect(&t), Ok(false));
    assert_eq!(b.inspect(&t), Err(Error::AlreadyUsed));
}

#[test]
fn external_writer_during_verification_can_be_overwritten_no_cas_claim() {
    let (b, raw, http) = setup();
    raw.seed(Target::OpenCodeGo, OLD);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *http.gate.lock().unwrap() = Some((entered_tx, release_rx));
    let t = b.begin(Provider::OpenCode, Action::Connect).unwrap();
    let worker = {
        let b = b.clone();
        thread::spawn(move || b.connect(&t, NEW.into()))
    };
    entered_rx.recv().unwrap();
    raw.seed(Target::OpenCodeGo, OTHER);
    release_tx.send(()).unwrap();
    assert_eq!(worker.join().unwrap(), Ok(()));
    assert_eq!(raw.value(Target::OpenCodeGo).as_deref(), Some(NEW));
}

#[test]
fn command_code_uses_pinned_identity_and_billing_before_write() {
    struct CommandHttp(Arc<Mutex<Vec<String>>>);
    impl Transport for CommandHttp {
        fn get(&self, r: Request<'_>) -> Result<Response, ProviderError> {
            assert_eq!(r.bearer, NEW);
            assert_eq!(r.user_agent, Some("cli"));
            let mut seen = self.0.lock().unwrap();
            seen.push(r.url.into());
            let body = match seen.len() {
                1 => r#"{"data":{"org":{"id":"test/org"}}}"#,
                2 => r#"{"credits":{"monthlyCredits":10}}"#,
                3 => r#"{"status":"active","planId":"individual-pro"}"#,
                _ => panic!("unexpected request"),
            };
            Ok(Response {
                status: 200,
                body: body.into(),
            })
        }
    }
    let raw = Fake::default();
    raw.seed(Target::OpenCodeGo, OTHER);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let b = UncertainSettings::new(raw.clone(), CommandHttp(seen.clone()));
    let t = b.begin(Provider::CommandCode, Action::Connect).unwrap();
    assert_eq!(b.connect(&t, NEW.into()), Ok(()));
    assert_eq!(
        &*seen.lock().unwrap(),
        &[
            "https://api.commandcode.ai/alpha/whoami?limits=1",
            "https://api.commandcode.ai/alpha/billing/credits?orgId=test%2Forg",
            "https://api.commandcode.ai/alpha/billing/subscriptions?orgId=test%2Forg",
        ]
    );
    assert_eq!(raw.value(Target::CommandCode).as_deref(), Some(NEW));
    assert_eq!(raw.value(Target::OpenCodeGo).as_deref(), Some(OTHER));
    let s = raw.0.lock().unwrap();
    assert_eq!((s.reads, s.writes, s.deletes), (0, 1, 0));
}

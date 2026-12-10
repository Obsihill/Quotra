use quotra_provider_settings::{Action, AtomicCredentialStore, Error, Provider, Settings};
use quotra_providers::{
    auth::{CredentialStore, COMMAND_CODE_RESOURCE, OPENCODE_RESOURCE},
    http::{Request, Response, Transport},
    ProviderError,
};
use std::{
    collections::{HashMap, VecDeque},
    sync::{mpsc, Arc, Mutex},
    thread,
};

const OLD: &str = "synthetic-old-secret";
const NEW: &str = "synthetic-new-secret";
const CREDITS: &str = r#"{"credits":{"monthlyCredits":10}}"#;
const SUB: &str = r#"{"status":"active","planId":"individual-pro"}"#;
const OPEN: &str = r#"{"usage":{"monthly":{"percent":30}}}"#;

#[derive(Default)]
struct StoreInner {
    keys: HashMap<String, String>,
    loads: usize,
    saves: usize,
    deletes: usize,
    fail_load: bool,
    fail_save: bool,
    fail_delete: bool,
}
#[derive(Clone, Default)]
struct Store(Arc<Mutex<StoreInner>>);
impl Store {
    fn seed(&self, resource: &str, key: &str) {
        self.0
            .lock()
            .unwrap()
            .keys
            .insert(resource.into(), key.into());
    }
    fn get(&self, resource: &str) -> Option<String> {
        self.0.lock().unwrap().keys.get(resource).cloned()
    }
}
impl CredentialStore for Store {
    fn load(&self, resource: &str) -> Result<Option<String>, ProviderError> {
        let mut inner = self.0.lock().unwrap();
        inner.loads += 1;
        if inner.fail_load {
            return Err(ProviderError(NEW.into()));
        }
        Ok(inner.keys.get(resource).cloned())
    }
    fn save(&self, resource: &str, key: &str) -> Result<(), ProviderError> {
        let mut inner = self.0.lock().unwrap();
        inner.saves += 1;
        if inner.fail_save {
            return Err(ProviderError(key.into()));
        }
        inner.keys.insert(resource.into(), key.into());
        Ok(())
    }
    fn delete(&self, resource: &str) -> Result<(), ProviderError> {
        let mut inner = self.0.lock().unwrap();
        inner.deletes += 1;
        if inner.fail_delete {
            return Err(ProviderError(NEW.into()));
        }
        inner.keys.remove(resource);
        Ok(())
    }
}
impl AtomicCredentialStore for Store {}

struct Gate {
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}
struct Reply {
    status: u16,
    body: String,
    error: bool,
    gate: Option<Gate>,
}
impl Reply {
    fn response(status: u16, body: &str) -> Self {
        Self {
            status,
            body: body.into(),
            error: false,
            gate: None,
        }
    }
    fn error() -> Self {
        Self {
            status: 0,
            body: NEW.into(),
            error: true,
            gate: None,
        }
    }
    fn paused(status: u16, body: &str) -> (Self, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        (
            Self {
                status,
                body: body.into(),
                error: false,
                gate: Some(Gate {
                    entered: started_tx,
                    release: release_rx,
                }),
            },
            started_rx,
            release_tx,
        )
    }
}
type CapturedRequest = (String, String, Option<String>);

#[derive(Clone, Default)]
struct FakeHttp {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
}
impl FakeHttp {
    fn push(&self, reply: Reply) {
        self.replies.lock().unwrap().push_back(reply);
    }
    fn opencode_ok(&self) {
        self.push(Reply::response(200, OPEN));
    }
    fn command_ok(&self) {
        self.push(Reply::response(
            200,
            r#"{"data":{"org":{"id":"test/org"}}}"#,
        ));
        self.push(Reply::response(200, CREDITS));
        self.push(Reply::response(200, SUB));
    }
    fn requests(&self) -> Vec<(String, String, Option<String>)> {
        self.requests.lock().unwrap().clone()
    }
}
impl Transport for FakeHttp {
    fn get(&self, req: Request<'_>) -> Result<Response, ProviderError> {
        self.requests.lock().unwrap().push((
            req.url.into(),
            req.bearer.into(),
            req.user_agent.map(str::to_owned),
        ));
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected request; fake never uses network");
        if let Some(gate) = reply.gate {
            gate.entered.send(()).unwrap();
            gate.release.recv().unwrap();
        }
        if reply.error {
            Err(ProviderError(reply.body))
        } else {
            Ok(Response {
                status: reply.status,
                body: reply.body,
            })
        }
    }
}
type Backend = Settings<Store, FakeHttp>;
fn setup() -> (Arc<Backend>, Store, FakeHttp) {
    let store = Store::default();
    let http = FakeHttp::default();
    (
        Arc::new(Settings::new(store.clone(), http.clone())),
        store,
        http,
    )
}
fn connect(b: &Backend, p: Provider, key: &str) -> Result<(), Error> {
    let t = b.begin(p, Action::Connect).unwrap();
    b.connect(&t, key.into())
}
fn verify(b: &Backend, p: Provider) -> Result<(), Error> {
    let t = b.begin(p, Action::VerifySaved).unwrap();
    b.verify_saved(&t)
}
fn disconnect(b: &Backend, p: Provider) -> Result<(), Error> {
    let t = b.begin(p, Action::Disconnect).unwrap();
    b.disconnect(&t)
}
fn inspect(b: &Backend, p: Provider) -> Result<bool, Error> {
    let t = b.begin(p, Action::Inspect).unwrap();
    b.inspect(&t)
}

#[test]
fn successful_command_connect_normalizes_and_uses_original_protocol() {
    let (b, store, http) = setup();
    store.seed(COMMAND_CODE_RESOURCE, OLD);
    http.command_ok();
    assert_eq!(
        connect(&b, Provider::CommandCode, &format!(" {NEW} ")),
        Ok(())
    );
    assert_eq!(store.get(COMMAND_CODE_RESOURCE).as_deref(), Some(NEW));
    let req = http.requests();
    assert_eq!(req.len(), 3);
    assert_eq!(req[0].0, "https://api.commandcode.ai/alpha/whoami?limits=1");
    assert_eq!(
        req[1].0,
        "https://api.commandcode.ai/alpha/billing/credits?orgId=test%2Forg"
    );
    assert_eq!(
        req[2].0,
        "https://api.commandcode.ai/alpha/billing/subscriptions?orgId=test%2Forg"
    );
    assert!(req
        .iter()
        .all(|r| r.1 == NEW && r.2.as_deref() == Some("cli")));
    let i = store.0.lock().unwrap();
    assert_eq!((i.loads, i.saves, i.deletes), (0, 1, 0));
}
#[test]
fn successful_opencode_connect_verify_inspect_disconnect() {
    let (b, store, http) = setup();
    store.seed(OPENCODE_RESOURCE, OLD);
    http.opencode_ok();
    assert_eq!(connect(&b, Provider::OpenCode, &format!(" {NEW} ")), Ok(()));
    assert_eq!(store.get(OPENCODE_RESOURCE).as_deref(), Some(NEW));
    assert_eq!(inspect(&b, Provider::OpenCode), Ok(true));
    http.opencode_ok();
    assert_eq!(verify(&b, Provider::OpenCode), Ok(()));
    assert_eq!(disconnect(&b, Provider::OpenCode), Ok(()));
    assert_eq!(inspect(&b, Provider::OpenCode), Ok(false));
    assert_eq!(verify(&b, Provider::OpenCode), Err(Error::NoCredential));
    let req = http.requests();
    assert_eq!(req.len(), 2);
    assert!(req
        .iter()
        .all(|r| r.0 == "https://opencode.ai/zen/go/v1/usage" && r.1 == NEW));
    let i = store.0.lock().unwrap();
    assert_eq!((i.saves, i.deletes), (1, 1));
}
#[test]
fn invalid_keys_do_not_request_or_change_credentials() {
    let (b, store, http) = setup();
    store.seed(COMMAND_CODE_RESOURCE, OLD);
    store.seed(OPENCODE_RESOURCE, OLD);
    for p in [Provider::CommandCode, Provider::OpenCode] {
        for key in ["", "   ", "bad key", "bad\nkey", "\tfoo", "key\u{7f}"] {
            assert_eq!(connect(&b, p, key), Err(Error::InvalidKey));
        }
    }
    assert_eq!(http.requests().len(), 0);
    assert_eq!(store.get(COMMAND_CODE_RESOURCE).as_deref(), Some(OLD));
    assert_eq!(store.get(OPENCODE_RESOURCE).as_deref(), Some(OLD));
    let i = store.0.lock().unwrap();
    assert_eq!((i.loads, i.saves, i.deletes), (0, 0, 0));
}
#[test]
fn failed_verification_preserves_old_and_redacts_hostile_errors_and_bodies() {
    for p in [Provider::CommandCode, Provider::OpenCode] {
        for reply in [
            Reply::response(401, NEW),
            Reply::response(403, NEW),
            Reply::response(429, NEW),
            Reply::response(302, NEW),
            Reply::response(500, NEW),
            Reply::response(200, NEW),
            Reply::error(),
        ] {
            let (b, store, http) = setup();
            let resource = if p == Provider::CommandCode {
                COMMAND_CODE_RESOURCE
            } else {
                OPENCODE_RESOURCE
            };
            store.seed(resource, OLD);
            http.push(reply);
            let result = connect(&b, p, NEW);
            assert_eq!(result, Err(Error::VerificationFailed));
            assert!(!format!("{result:?} {}", result.unwrap_err()).contains(NEW));
            assert_eq!(store.get(resource).as_deref(), Some(OLD));
            let i = store.0.lock().unwrap();
            assert_eq!((i.saves, i.deletes), (0, 0));
        }
    }
}
#[test]
fn command_fails_at_each_step_without_saving() {
    for bad_step in 0..3 {
        let (b, store, http) = setup();
        store.seed(COMMAND_CODE_RESOURCE, OLD);
        for step in 0..=bad_step {
            http.push(if step == bad_step {
                Reply::response(401, NEW)
            } else if step == 0 {
                Reply::response(200, "{}")
            } else {
                Reply::response(200, CREDITS)
            });
        }
        assert_eq!(
            connect(&b, Provider::CommandCode, NEW),
            Err(Error::VerificationFailed)
        );
        assert_eq!(http.requests().len(), bad_step + 1);
        assert_eq!(store.get(COMMAND_CODE_RESOURCE).as_deref(), Some(OLD));
        assert_eq!(store.0.lock().unwrap().saves, 0);
    }
}
#[test]
fn save_load_delete_failures_are_redacted_and_preserve_store() {
    let (b, store, http) = setup();
    store.seed(OPENCODE_RESOURCE, OLD);
    store.0.lock().unwrap().fail_save = true;
    http.opencode_ok();
    assert_eq!(
        connect(&b, Provider::OpenCode, NEW),
        Err(Error::StorageFailed)
    );
    assert_eq!(store.get(OPENCODE_RESOURCE).as_deref(), Some(OLD));
    store.0.lock().unwrap().fail_load = true;
    assert_eq!(verify(&b, Provider::OpenCode), Err(Error::StorageFailed));
    assert_eq!(inspect(&b, Provider::OpenCode), Err(Error::StorageFailed));
    store.0.lock().unwrap().fail_delete = true;
    assert_eq!(
        disconnect(&b, Provider::OpenCode),
        Err(Error::StorageFailed)
    );
    assert_eq!(store.get(OPENCODE_RESOURCE).as_deref(), Some(OLD));
    assert!(!format!("{:?} {}", Error::StorageFailed, Error::StorageFailed).contains(NEW));
}
#[test]
fn verify_saved_failure_and_invalid_stored_key_never_modify() {
    let (b, store, http) = setup();
    store.seed(OPENCODE_RESOURCE, OLD);
    http.push(Reply::response(401, NEW));
    assert_eq!(
        verify(&b, Provider::OpenCode),
        Err(Error::VerificationFailed)
    );
    assert_eq!(store.get(OPENCODE_RESOURCE).as_deref(), Some(OLD));
    store.seed(OPENCODE_RESOURCE, "bad\rkey");
    assert_eq!(verify(&b, Provider::OpenCode), Err(Error::InvalidKey));
    store.seed(OPENCODE_RESOURCE, " ");
    assert_eq!(inspect(&b, Provider::OpenCode), Ok(false));
    let i = store.0.lock().unwrap();
    assert_eq!((i.saves, i.deletes), (0, 0));
}
#[test]
fn provider_response_content_never_reaches_public_result() {
    let (b, _, http) = setup();
    // Untrusted server can place the key in a successful planId/history key.
    http.push(Reply::response(200, "{}"));
    http.push(Reply::response(200, CREDITS));
    http.push(Reply::response(200, &format!(r#"{{"planId":"{NEW}"}}"#)));
    let t = b.begin(Provider::CommandCode, Action::Connect).unwrap();
    let result = b.connect(&t, NEW.into());
    assert_eq!(result, Ok(()));
    assert!(!format!("{result:?} {t:?}").contains(NEW));
}
#[test]
fn tickets_are_single_use_bound_to_instance_and_action() {
    let (b, _, http) = setup();
    let (other, _, _) = setup();
    let t = b.begin(Provider::OpenCode, Action::Connect).unwrap();
    assert_eq!(b.disconnect(&t), Err(Error::WrongAction));
    assert_eq!(other.connect(&t, NEW.into()), Err(Error::Stale));
    http.opencode_ok();
    assert_eq!(b.connect(&t, NEW.into()), Ok(()));
    assert_eq!(b.connect(&t, NEW.into()), Err(Error::AlreadyUsed));
    assert!(b.is_current(&t));
    assert!(!other.is_current(&t));
    b.invalidate(Provider::OpenCode).unwrap();
    assert!(!b.is_current(&t));
    assert_eq!(b.connect(&t, NEW.into()), Err(Error::Stale));
}
#[test]
fn disconnected_during_pending_connect_prevents_stale_save() {
    let (b, store, http) = setup();
    store.seed(OPENCODE_RESOURCE, OLD);
    let (reply, started, release) = Reply::paused(200, OPEN);
    http.push(reply);
    let t = b.begin(Provider::OpenCode, Action::Connect).unwrap();
    let worker = {
        let b = b.clone();
        let t = t.clone();
        thread::spawn(move || b.connect(&t, NEW.into()))
    };
    started.recv().unwrap();
    assert_eq!(disconnect(&b, Provider::OpenCode), Ok(()));
    release.send(()).unwrap();
    assert_eq!(worker.join().unwrap(), Err(Error::Stale));
    assert!(!b.is_current(&t));
    assert_eq!(store.get(OPENCODE_RESOURCE), None);
    let i = store.0.lock().unwrap();
    assert_eq!((i.saves, i.deletes), (0, 1));
}
#[test]
fn latest_reservation_wins_even_when_old_completes_last() {
    let (b, store, http) = setup();
    store.seed(OPENCODE_RESOURCE, OLD);
    let (reply, started, release) = Reply::paused(200, OPEN);
    http.push(reply);
    http.opencode_ok();
    let older = b.begin(Provider::OpenCode, Action::Connect).unwrap();
    let worker = {
        let b = b.clone();
        let t = older.clone();
        thread::spawn(move || b.connect(&t, "synthetic-first".into()))
    };
    started.recv().unwrap();
    let latest = b.begin(Provider::OpenCode, Action::Connect).unwrap();
    assert_eq!(b.connect(&latest, NEW.into()), Ok(()));
    release.send(()).unwrap();
    assert_eq!(worker.join().unwrap(), Err(Error::Stale));
    assert_eq!(store.get(OPENCODE_RESOURCE).as_deref(), Some(NEW));
    assert!(!b.is_current(&older));
    assert!(b.is_current(&latest));
    assert_eq!(store.0.lock().unwrap().saves, 1);
}
#[test]
fn verify_saved_superseded_by_replacement_cannot_publish_success() {
    let (b, store, http) = setup();
    store.seed(OPENCODE_RESOURCE, OLD);
    let (reply, started, release) = Reply::paused(200, OPEN);
    http.push(reply);
    http.opencode_ok();
    let old = b.begin(Provider::OpenCode, Action::VerifySaved).unwrap();
    let worker = {
        let b = b.clone();
        let t = old.clone();
        thread::spawn(move || b.verify_saved(&t))
    };
    started.recv().unwrap();
    assert_eq!(connect(&b, Provider::OpenCode, NEW), Ok(()));
    release.send(()).unwrap();
    assert_eq!(worker.join().unwrap(), Err(Error::Stale));
    assert!(!b.is_current(&old));
    assert_eq!(store.get(OPENCODE_RESOURCE).as_deref(), Some(NEW));
}
#[test]
fn independent_providers_do_not_supersede_each_other() {
    let (b, store, http) = setup();
    let (reply, started, release) = Reply::paused(200, OPEN);
    http.push(reply);
    let t = b.begin(Provider::OpenCode, Action::Connect).unwrap();
    let worker = {
        let b = b.clone();
        let t = t.clone();
        thread::spawn(move || b.connect(&t, NEW.into()))
    };
    started.recv().unwrap();
    assert_eq!(disconnect(&b, Provider::CommandCode), Ok(()));
    release.send(()).unwrap();
    assert_eq!(worker.join().unwrap(), Ok(()));
    assert!(b.is_current(&t));
    assert_eq!(store.get(OPENCODE_RESOURCE).as_deref(), Some(NEW));
}
#[test]
fn window_close_invalidation_blocks_pending_commit() {
    let (b, store, http) = setup();
    store.seed(OPENCODE_RESOURCE, OLD);
    let (reply, started, release) = Reply::paused(200, OPEN);
    http.push(reply);
    let t = b.begin(Provider::OpenCode, Action::Connect).unwrap();
    let worker = {
        let b = b.clone();
        let t = t.clone();
        thread::spawn(move || b.connect(&t, NEW.into()))
    };
    started.recv().unwrap();
    b.invalidate(Provider::OpenCode).unwrap();
    release.send(()).unwrap();
    assert_eq!(worker.join().unwrap(), Err(Error::Stale));
    assert_eq!(store.get(OPENCODE_RESOURCE).as_deref(), Some(OLD));
}

#[test]
fn earlier_worker_dispatched_late_never_sends_or_saves() {
    let (b, store, http) = setup();
    store.seed(OPENCODE_RESOURCE, OLD);
    let old = b.begin(Provider::OpenCode, Action::Connect).unwrap();
    let new = b.begin(Provider::OpenCode, Action::Connect).unwrap();
    assert_eq!(b.connect(&old, "synthetic-first".into()), Err(Error::Stale));
    assert!(http.requests().is_empty());
    http.opencode_ok();
    assert_eq!(b.connect(&new, NEW.into()), Ok(()));
    assert_eq!(store.get(OPENCODE_RESOURCE).as_deref(), Some(NEW));
}

#[test]
fn malformed_success_responses_never_save_for_either_provider() {
    for (provider, replies) in [
        (
            Provider::OpenCode,
            vec![Reply::response(200, r#"{"usage":{"monthly":{}}}"#)],
        ),
        (
            Provider::CommandCode,
            vec![
                Reply::response(200, "{}"),
                Reply::response(200, "{}"),
                Reply::response(200, SUB),
            ],
        ),
        (
            Provider::CommandCode,
            vec![
                Reply::response(200, "{}"),
                Reply::response(200, CREDITS),
                Reply::response(200, "[]"),
            ],
        ),
    ] {
        let (b, store, http) = setup();
        let resource = if provider == Provider::CommandCode {
            COMMAND_CODE_RESOURCE
        } else {
            OPENCODE_RESOURCE
        };
        store.seed(resource, OLD);
        for r in replies {
            http.push(r);
        }
        assert_eq!(connect(&b, provider, NEW), Err(Error::VerificationFailed));
        assert_eq!(store.get(resource).as_deref(), Some(OLD));
        let i = store.0.lock().unwrap();
        assert_eq!((i.saves, i.deletes), (0, 0));
    }
}

#[test]
fn invalid_newer_attempt_supersedes_old_verified_attempt() {
    let (b, store, http) = setup();
    store.seed(OPENCODE_RESOURCE, OLD);
    let (reply, started, release) = Reply::paused(200, OPEN);
    http.push(reply);
    let old = b.begin(Provider::OpenCode, Action::Connect).unwrap();
    let worker = {
        let b = b.clone();
        thread::spawn(move || b.connect(&old, NEW.into()))
    };
    started.recv().unwrap();
    assert_eq!(
        connect(&b, Provider::OpenCode, "bad key"),
        Err(Error::InvalidKey)
    );
    release.send(()).unwrap();
    assert_eq!(worker.join().unwrap(), Err(Error::Stale));
    assert_eq!(store.get(OPENCODE_RESOURCE).as_deref(), Some(OLD));
    assert_eq!(store.0.lock().unwrap().saves, 0);
}

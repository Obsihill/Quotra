use super::*;
use quotra_claude::oauth::parse_credential;
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicI64, AtomicUsize},
    time::Instant,
};

const SECRET: &str = "synthetic-secret-not-for-production";
const BODY: &str = r#"{"seven_day":{"utilization":35,"resets_at":"2026-01-03T00:00:00Z"},"five_hour":{"utilization":75,"resets_at":"2026-01-02T00:00:00Z"}}"#;
fn credential(token: &str, plan: &str, expiry: i64, scope: &str) -> Credential {
    parse_credential(&format!(r#"{{"claudeAiOauth":{{"accessToken":"{token}","refreshToken":"synthetic-refresh","expiresAt":{expiry},"subscriptionType":"{plan}","scopes":["{scope}"]}}}}"#)).unwrap()
}
fn standard() -> Credential {
    credential(SECRET, "max", 50_000_000, "user:profile")
}
struct FakeCredentials {
    default: Credential,
    next: VecDeque<Result<Credential, Error>>,
    reads: Arc<AtomicUsize>,
}
impl CredentialSource for FakeCredentials {
    fn read_credential(&mut self) -> Result<Credential, Error> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.next
            .pop_front()
            .unwrap_or_else(|| Ok(self.default.clone()))
    }
}
struct FakeTransport {
    responses: VecDeque<Result<UsageResponse, Error>>,
    calls: Arc<AtomicUsize>,
}
impl UsageTransport for FakeTransport {
    fn get_usage(&mut self, endpoint: &str, bearer: &str) -> Result<UsageResponse, Error> {
        assert_eq!(endpoint, usage::USAGE_ENDPOINT);
        assert_eq!(bearer, SECRET);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.responses
            .pop_front()
            .expect("unexpected transport call")
    }
}
fn response(status: u16, body: &str, retry_after: Option<&str>) -> Result<UsageResponse, Error> {
    Ok(UsageResponse {
        status,
        body: body.into(),
        retry_after: retry_after.map(str::to_owned),
    })
}
fn adapters(
    responses: Vec<Result<UsageResponse, Error>>,
) -> (
    FakeCredentials,
    FakeTransport,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let reads = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    (
        FakeCredentials {
            default: standard(),
            next: VecDeque::new(),
            reads: reads.clone(),
        },
        FakeTransport {
            responses: responses.into(),
            calls: calls.clone(),
        },
        reads,
        calls,
    )
}
fn poll<S, T>(source: &ClaudeSource<S, T>) -> Result<ProviderSnapshot, FetchError>
where
    S: CredentialSource + Send + 'static,
    T: UsageTransport + Send + 'static,
{
    source.run(|| false)
}

#[test]
fn success_maps_all_window_plan_and_history_fields() {
    let (s, t, reads, calls) = adapters(vec![
        response(200, BODY, None),
        response(200, r#"{"five_hour":{"utilization":125}}"#, None),
    ]);
    let source = ClaudeSource::with_clock(s, t, || 1_000);
    let v = poll(&source).unwrap();
    assert_eq!(v.primary.as_ref().unwrap().used, 0.35);
    assert_eq!(
        v.primary.as_ref().unwrap().resets_at.unwrap().timestamp(),
        1_767_398_400
    );
    assert_eq!(v.secondary.as_ref().unwrap().used, 0.75);
    assert_eq!(
        v.secondary.as_ref().unwrap().resets_at.unwrap().timestamp(),
        1_767_312_000
    );
    assert_eq!(v.plan.as_deref(), Some("Claude Max"));
    assert_eq!(v.history_key.as_deref(), Some("claude"));
    assert_eq!(v.primary_label.as_deref(), Some("주간"));
    assert_eq!(v.secondary_label.as_deref(), Some("5시간"));
    assert_eq!(v.note.as_deref(), Some("Claude Code 로그인으로 조회"));
    assert_eq!(v.captured_at, None);
    let v = poll(&source).unwrap();
    assert_eq!(v.primary.unwrap().used, 1.0);
    assert!(v.secondary.is_none());
    assert_eq!(v.history_key.as_deref(), Some("claude-five-hour"));
    assert_eq!(v.primary_label.as_deref(), Some("5시간"));
    assert_eq!(reads.load(Ordering::SeqCst), 4);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn backoff_is_shared_across_polls_and_clones() {
    let (s, t, reads, calls) = adapters(vec![
        response(429, SECRET, Some("180")),
        response(200, BODY, None),
    ]);
    let now = Arc::new(AtomicI64::new(1_000));
    let clock = now.clone();
    let source = ClaudeSource::with_clock(s, t, move || clock.load(Ordering::SeqCst));
    assert_eq!(
        poll(&source),
        Err(FetchError::Failed(
            "Claude usage rate limited until Unix time 1180".into()
        ))
    );
    now.store(1_179, Ordering::SeqCst);
    assert_eq!(
        poll(&source.clone()),
        Err(FetchError::Failed(
            "Claude usage rate limited until Unix time 1180".into()
        ))
    );
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    now.store(1_180, Ordering::SeqCst);
    assert!(poll(&source).is_ok());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn classifies_disconnection_failures_and_never_echoes_sensitive_input() {
    for (status, disconnected, expected) in [
        (401, true, "login missing or rejected"),
        (403, false, "403"),
        (429, false, "rate limited"),
        (500, false, "500"),
    ] {
        let (s, t, _, _) = adapters(vec![response(status, SECRET, Some(SECRET))]);
        let e = poll(&ClaudeSource::with_clock(s, t, || 1_000)).unwrap_err();
        let message = match &e {
            FetchError::NotConnected(s) | FetchError::Failed(s) => s,
        };
        assert_eq!(matches!(e, FetchError::NotConnected(_)), disconnected);
        assert!(message.contains(expected));
        assert!(!format!("{e:?}").contains(SECRET));
    }
    for error in [
        Error::InvalidCredential,
        Error::UnsafeCredentialFile,
        Error::Network,
        Error::InvalidResponse,
    ] {
        let (mut s, t, _, calls) = adapters(vec![]);
        s.next.push_back(Err(error));
        let e = poll(&ClaudeSource::with_clock(s, t, || 1_000)).unwrap_err();
        assert!(matches!(e, FetchError::Failed(_)));
        assert!(!format!("{e:?}").contains(SECRET));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
    let (s, t, _, _) = adapters(vec![response(200, SECRET, None)]);
    let e = poll(&ClaudeSource::with_clock(s, t, || 1_000)).unwrap_err();
    assert_eq!(
        e,
        FetchError::Failed("Claude usage response format is invalid".into())
    );
}

#[test]
fn expiry_and_scope_fail_closed_without_transport() {
    for cred in [
        credential(SECRET, "pro", 1_001_000, "user:profile"),
        credential(SECRET, "pro", 50_000_000, "other"),
    ] {
        let (mut s, t, _, calls) = adapters(vec![]);
        s.default = cred;
        let e = poll(&ClaudeSource::with_clock(s, t, || 1_000)).unwrap_err();
        assert!(matches!(e, FetchError::Failed(_)));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn changed_or_unreadable_second_credential_never_publishes_usage() {
    for second in [
        Ok(credential(
            "different-synthetic",
            "max",
            50_000_000,
            "user:profile",
        )),
        Ok(credential(SECRET, "pro", 50_000_000, "user:profile")),
        Err(Error::UnsafeCredentialFile),
    ] {
        let (mut s, t, reads, calls) = adapters(vec![response(200, BODY, None)]);
        s.next = vec![Ok(standard()), second].into();
        let e = poll(&ClaudeSource::with_clock(s, t, || 1_000)).unwrap_err();
        assert!(matches!(e, FetchError::NotConnected(_)));
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

struct BlockedTransport {
    started: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    calls: Arc<AtomicUsize>,
}
impl UsageTransport for BlockedTransport {
    fn get_usage(&mut self, _: &str, _: &str) -> Result<UsageResponse, Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.send(()).unwrap();
        self.release.recv().unwrap();
        response(429, SECRET, Some("180"))
    }
}
#[test]
fn cancellation_returns_promptly_but_keeps_busy_gate_and_late_429() {
    let (s, _, reads, calls) = adapters(vec![]);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let t = BlockedTransport {
        started: started_tx,
        release: release_rx,
        calls: calls.clone(),
    };
    let now = Arc::new(AtomicI64::new(1_000));
    let clock = now.clone();
    let source = ClaudeSource::with_clock(s, t, move || clock.load(Ordering::SeqCst));
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_worker = cancelled.clone();
    let copy = source.clone();
    let (result_tx, result_rx) = mpsc::channel();
    let caller = thread::spawn(move || {
        result_tx
            .send(copy.run(move || cancel_worker.load(Ordering::SeqCst)))
            .unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    cancelled.store(true, Ordering::SeqCst);
    assert_eq!(
        result_rx.recv_timeout(Duration::from_millis(500)).unwrap(),
        Err(FetchError::Failed(CANCELLED.into()))
    );
    caller.join().unwrap();
    assert_eq!(poll(&source), Err(FetchError::Failed(BUSY.into())));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    now.store(1_500, Ordering::SeqCst);
    release_tx.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    while source.busy.load(Ordering::Acquire) && Instant::now() < end {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(!source.busy.load(Ordering::Acquire));
    assert_eq!(
        poll(&source),
        Err(FetchError::Failed(
            "Claude usage rate limited until Unix time 1680".into()
        ))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[test]
fn already_cancelled_does_no_work() {
    let (s, t, reads, calls) = adapters(vec![]);
    let source = ClaudeSource::with_clock(s, t, || 1_000);
    assert_eq!(
        source.run(|| true),
        Err(FetchError::Failed(CANCELLED.into()))
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

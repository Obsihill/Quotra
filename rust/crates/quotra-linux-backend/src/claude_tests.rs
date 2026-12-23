//! Deterministic offline tests: synthetic files, fake transports, no system HOME.
use super::*;
use crate::{
    catalog, codex_bound, credit,
    key_bound::{CheckedKey, Kind},
    sanitized, Backend, Engine,
};
use quotra_claude::usage::{UsageResponse, UsageTransport};
use quotra_providers::{
    auth::CredentialStore,
    http::{Request, Response, Transport},
    ProviderError, WindowUsage,
};
use quotra_runtime::{Coordinator, Event, StateView, SystemClock};
use std::{collections::VecDeque, fs, sync::atomic::AtomicUsize};

const NOW: i64 = 1_800_000_000;
const BODY: &str = r#"{"seven_day":{"utilization":42,"resets_at":"2030-01-01T00:00:00Z"},"five_hour":{"utilization":21,"resets_at":"2030-01-01T00:00:00Z"}}"#;
static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "quotra-claude-synthetic-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn credential(&self, token: &str) {
        fs::write(self.0.join(".credentials.json"), format!(r#"{{"claudeAiOauth":{{"accessToken":"{token}","refreshToken":"synthetic-refresh","expiresAt":1900000000000,"subscriptionType":"max","scopes":["user:profile"]}}}}"#)).unwrap();
    }
    fn stale_prior_session_sample(&self) -> Vec<u8> {
        fs::create_dir_all(self.0.join("quotra")).unwrap();
        // This deliberately models the unsafe producer case: an old session's
        // quota is freshly stamped with the new credential file's digest.
        let digest =
            quotra_claude::fingerprint(&fs::read(self.0.join(".credentials.json")).unwrap());
        let data = serde_json::json!({"captured_at":chrono::DateTime::from_timestamp(NOW, 0).unwrap().to_rfc3339(),
            "credential_fingerprint":digest,"five_hour":{"used_percentage":97,"resets_at":NOW+1000},"seven_day":{"used_percentage":97,"resets_at":NOW+2000}}).to_string().into_bytes();
        fs::write(self.0.join("quotra/statusline-usage.json"), &data).unwrap();
        data
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

enum Reply {
    Ok,
    HttpError,
    Unauthorized,
    Forbidden,
    RateLimited,
    NetworkError,
    Block(mpsc::Sender<String>, mpsc::Receiver<()>),
    BlockUnauthorized(mpsc::Sender<String>, mpsc::Receiver<()>),
}
#[derive(Clone)]
struct Fake {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    bearers: Arc<Mutex<Vec<String>>>,
}
impl Fake {
    fn new(replies: Vec<Reply>) -> Self {
        Self {
            replies: Arc::new(Mutex::new(replies.into())),
            bearers: Arc::new(Mutex::new(Vec::new())),
        }
    }
}
impl UsageTransport for Fake {
    fn get_usage(&mut self, endpoint: &str, bearer: &str) -> Result<UsageResponse, Error> {
        assert_eq!(endpoint, quotra_claude::usage::USAGE_ENDPOINT);
        self.bearers.lock().unwrap().push(bearer.into());
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected synthetic HTTP request");
        let status = match reply {
            Reply::Ok => 200,
            Reply::HttpError => 503,
            Reply::Unauthorized => 401,
            Reply::Forbidden => 403,
            Reply::RateLimited => 429,
            Reply::NetworkError => return Err(Error::Network),
            Reply::Block(entered, release) => {
                entered.send(bearer.into()).unwrap();
                release.recv_timeout(Duration::from_secs(5)).unwrap();
                200
            }
            Reply::BlockUnauthorized(entered, release) => {
                entered.send(bearer.into()).unwrap();
                release.recv_timeout(Duration::from_secs(5)).unwrap();
                401
            }
        };
        Ok(UsageResponse {
            status,
            body: BODY.into(),
            retry_after: None,
        })
    }
}
fn fixture(home: &Scratch, fake: Fake) -> Arc<BoundClaude> {
    let path = home.0.join(".credentials.json");
    let discover: Discover = Arc::new(move || Ok(path.clone()));
    Arc::new(
        BoundClaude::spawn(Box::new(move |state| {
            Ok(Box::new(ClaudeSource::with_clock(
                MonitoredCredentials::new(discover, state),
                fake,
                || NOW,
            )))
        }))
        .unwrap(),
    )
}
fn coordinator(source: Arc<dyn UsageSource>) -> Coordinator {
    let entry = catalog()
        .unwrap()
        .into_iter()
        .find(|item| item.id == "claude")
        .unwrap();
    Coordinator::new_without_sampling(
        vec![entry],
        vec![("claude".into(), sanitized(source))],
        Arc::new(SystemClock::default()),
    )
    .unwrap()
}
fn refresh(c: &Coordinator, events: &mpsc::Receiver<Event>) -> StateView {
    c.request_refresh().unwrap();
    c.tick();
    match events.recv_timeout(Duration::from_secs(3)).unwrap() {
        Event::StateChanged(state) => state,
        Event::Sampled(_) => panic!("history sampling must be disabled"),
    }
}
fn wait_busy(source: &BoundClaude) {
    let end = Instant::now() + Duration::from_secs(3);
    while source.busy.load(Ordering::Acquire) {
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn prior_session_sample_even_with_current_digest_is_never_a_fallback() {
    let home = Scratch::new();
    home.credential("synthetic-b");
    let sample = home.stale_prior_session_sample();
    // Negative control: the old fallback really accepts this stale-session
    // sample, despite its digest matching the new account's file.
    let old = quotra_claude_source::StatuslineFallbackSource::with_clock(
        &home.0,
        Fake::new(vec![Reply::HttpError]),
        || NOW,
    )
    .unwrap();
    let mut old_coordinator = coordinator(Arc::new(old));
    let old_events = old_coordinator.subscribe();
    let old_result = refresh(&old_coordinator, &old_events);
    assert_eq!(old_result.providers[0].primary.as_ref().unwrap().used, 0.97);
    old_coordinator.shutdown();
    let fake = Fake::new(vec![Reply::HttpError, Reply::Ok]);
    let source = fixture(&home, fake.clone());
    let mut c = coordinator(source.clone());
    let events = c.subscribe();
    let failed = refresh(&c, &events);
    assert!(failed.providers[0].primary.is_none());
    assert!(!source.visible(&failed.providers[0].note));
    let good = refresh(&c, &events);
    assert_eq!(good.providers[0].primary.as_ref().unwrap().used, 0.42);
    assert!(source.visible(&good.providers[0].note));
    assert!(good.providers[0].history_key.is_none() && good.last_sample_at.is_none());
    assert_eq!(
        fs::read(home.0.join("quotra/statusline-usage.json")).unwrap(),
        sample
    );
    assert_eq!(
        &*fake.bearers.lock().unwrap(),
        &["synthetic-b", "synthetic-b"]
    );
    c.shutdown();
    source.close();
}

#[test]
fn observed_change_between_polls_discards_old_before_using_new_credential() {
    let home = Scratch::new();
    home.credential("synthetic-a");
    let fake = Fake::new(vec![Reply::Ok, Reply::Ok]);
    let source = fixture(&home, fake.clone());
    let mut c = coordinator(source.clone());
    let events = c.subscribe();
    let old = refresh(&c, &events).providers.remove(0);
    assert!(source.visible(&old.note));
    home.credential("synthetic-b");
    let changed = refresh(&c, &events).providers.remove(0);
    assert!(!source.visible(&old.note));
    assert!(!changed.linked && changed.primary.is_none());
    assert_eq!(&*fake.bearers.lock().unwrap(), &["synthetic-a"]);
    let next = refresh(&c, &events).providers.remove(0);
    assert!(source.visible(&next.note) && !source.visible(&old.note));
    assert_ne!(next.note, old.note);
    assert_eq!(
        &*fake.bearers.lock().unwrap(),
        &["synthetic-a", "synthetic-b"]
    );
    source.expire_for_test();
    assert!(!source.visible(&next.note));
    c.shutdown();
    source.close();
}

#[test]
fn path_switch_and_unreadable_credentials_hide_previous_observation() {
    let first = Scratch::new();
    first.credential("synthetic-a");
    let second = Scratch::new();
    second.credential("synthetic-a");
    let current = Arc::new(Mutex::new(first.0.join(".credentials.json")));
    let selected = current.clone();
    let discover: Discover = Arc::new(move || Ok(selected.lock().unwrap().clone()));
    let fake = Fake::new(vec![Reply::Ok, Reply::Ok]);
    let client = fake.clone();
    let source = Arc::new(
        BoundClaude::spawn(Box::new(move |state| {
            Ok(Box::new(ClaudeSource::with_clock(
                MonitoredCredentials::new(discover, state),
                client,
                || NOW,
            )))
        }))
        .unwrap(),
    );
    let mut c = coordinator(source.clone());
    let events = c.subscribe();
    let old = refresh(&c, &events).providers.remove(0);
    *current.lock().unwrap() = second.0.join(".credentials.json");
    let changed = refresh(&c, &events).providers.remove(0);
    assert!(!changed.linked && changed.primary.is_none() && !source.visible(&old.note));
    assert_eq!(fake.bearers.lock().unwrap().len(), 1);
    let next = refresh(&c, &events).providers.remove(0);
    assert!(source.visible(&next.note));
    fs::remove_file(second.0.join(".credentials.json")).unwrap();
    let missing = refresh(&c, &events).providers.remove(0);
    assert!(!missing.linked && missing.primary.is_none() && !source.visible(&next.note));
    assert_eq!(fake.bearers.lock().unwrap().len(), 2);
    c.shutdown();
    source.close();
}

#[test]
fn midflight_switch_discards_response_and_never_rebinds_old_marker() {
    let home = Scratch::new();
    home.credential("synthetic-a");
    let (entered, waiting) = mpsc::channel();
    let (release, go) = mpsc::channel();
    let fake = Fake::new(vec![Reply::Ok, Reply::Block(entered, go), Reply::Ok]);
    let source = fixture(&home, fake.clone());
    let mut c = coordinator(source.clone());
    let events = c.subscribe();
    let old = refresh(&c, &events).providers.remove(0);
    c.request_refresh().unwrap();
    c.tick();
    assert_eq!(
        waiting.recv_timeout(Duration::from_secs(3)).unwrap(),
        "synthetic-a"
    );
    assert!(!source.visible(&old.note));
    home.credential("synthetic-b");
    release.send(()).unwrap();
    let changed = match events.recv_timeout(Duration::from_secs(3)).unwrap() {
        Event::StateChanged(state) => state.providers[0].clone(),
        _ => panic!("no history"),
    };
    assert!(!changed.linked && changed.primary.is_none());
    assert!(!source.visible(&old.note));
    let next = refresh(&c, &events).providers.remove(0);
    assert!(source.visible(&next.note) && !source.visible(&old.note));
    assert_eq!(
        &*fake.bearers.lock().unwrap(),
        &["synthetic-a", "synthetic-a", "synthetic-b"]
    );
    c.shutdown();
    source.close();
}

#[test]
fn out_of_order_completion_cannot_restore_prior_marker() {
    let mut state = State::default();
    let older = state.begin().unwrap();
    let newer = state.begin().unwrap();
    let snapshot = || ProviderSnapshot {
        primary: Some(WindowUsage {
            used: 0.4,
            resets_at: None,
        }),
        ..Default::default()
    };
    let accepted = state.finish(newer, Ok(snapshot())).unwrap();
    let marker = accepted.note.unwrap();
    assert!(matches!(
        state.finish(older, Ok(snapshot())),
        Err(FetchError::NotConnected(_))
    ));
    assert_eq!(state.published.as_ref().unwrap().0, marker);
    state.invalidate();
    assert!(state.published.is_none());
    assert!(state.finish(newer, Ok(snapshot())).is_err());
}

struct NoIo;
impl Transport for NoIo {
    fn get(&self, _: Request<'_>) -> Result<Response, ProviderError> {
        panic!("unexpected HTTP")
    }
}
impl CredentialStore for NoIo {
    fn load(&self, _: &str) -> Result<Option<String>, ProviderError> {
        panic!("unexpected store load")
    }
    fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> {
        panic!("unexpected store write")
    }
    fn delete(&self, _: &str) -> Result<(), ProviderError> {
        panic!("unexpected store delete")
    }
}
#[test]
fn expired_marker_hides_projected_row_even_if_coordinator_retains_values() {
    let home = Scratch::new();
    home.credential("synthetic-a");
    let fake = Fake::new(vec![Reply::Ok]);
    let source = fixture(&home, fake.clone());
    let c = coordinator(source.clone());
    let events = c.subscribe();
    refresh(&c, &events);
    let io = Arc::new(NoIo);
    let codex = Arc::new(codex_bound::BoundCodex::system(io.clone()));
    let command = Arc::new(CheckedKey::new(io.clone(), io.clone(), Kind::CommandCode));
    let opencode = Arc::new(CheckedKey::new(io.clone(), io, Kind::OpenCode));
    let mut backend = Backend {
        engine: Engine::LiveBound {
            coordinator: c,
            codex,
            claude: source.clone(),
            command,
            opencode,
        },
        credit: credit::Credit::demo(),
    };
    assert!(backend.snapshot()[0].primary.is_some());
    source.expire_for_test();
    let Engine::LiveBound { coordinator, .. } = &backend.engine else {
        unreachable!()
    };
    assert!(coordinator.state().providers[0].primary.is_some());
    assert!(backend.snapshot()[0].primary.is_none());
    assert_eq!(fake.bearers.lock().unwrap().len(), 1);
    backend.shutdown();
}
#[test]
fn manual_refresh_clears_values_and_rejects_inflight_completion() {
    let home = Scratch::new();
    home.credential("synthetic-a");
    let (entered, waiting) = mpsc::channel();
    let (release, go) = mpsc::channel();
    let fake = Fake::new(vec![Reply::Ok, Reply::Block(entered, go), Reply::Ok]);
    let source = fixture(&home, fake);
    let c = coordinator(source.clone());
    let events = c.subscribe();
    let old = refresh(&c, &events).providers.remove(0);
    let io = Arc::new(NoIo);
    let codex = Arc::new(codex_bound::BoundCodex::system(io.clone()));
    let command = Arc::new(CheckedKey::new(io.clone(), io.clone(), Kind::CommandCode));
    let opencode = Arc::new(CheckedKey::new(io.clone(), io, Kind::OpenCode));
    let mut backend = Backend {
        engine: Engine::LiveBound {
            coordinator: c,
            codex,
            claude: source.clone(),
            command,
            opencode,
        },
        credit: credit::Credit::demo(),
    };
    assert!(backend.snapshot()[0].primary.is_some());
    let Engine::LiveBound { coordinator, .. } = &backend.engine else {
        unreachable!()
    };
    coordinator.request_refresh().unwrap();
    coordinator.tick();
    waiting.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(backend.snapshot()[0].primary.is_none());
    backend.refresh();
    assert!(backend.snapshot()[0].primary.is_none() && !source.visible(&old.note));
    let Engine::LiveBound { coordinator, .. } = &backend.engine else {
        unreachable!()
    };
    assert!(coordinator.state().providers[0].primary.is_none());
    let _ = events.recv_timeout(Duration::from_secs(3)).unwrap(); // manual clear
    release.send(()).unwrap();
    wait_busy(&source);
    assert!(
        events.recv_timeout(Duration::from_millis(200)).is_err(),
        "invalidated completion must not publish"
    );
    assert!(coordinator.state().providers[0].primary.is_none());
    coordinator.tick();
    let _ = events.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(backend.snapshot()[0].primary.is_some());
    backend.shutdown();
}

#[test]
fn cancelled_request_keeps_inner_busy_gate_until_io_returns() {
    let home = Scratch::new();
    home.credential("synthetic-a");
    let (entered, waiting) = mpsc::channel();
    let (release, go) = mpsc::channel();
    let fake = Fake::new(vec![Reply::Block(entered, go), Reply::Ok]);
    let source = fixture(&home, fake.clone());
    let mut first = coordinator(source.clone());
    let old_events = first.subscribe();
    first.request_refresh().unwrap();
    first.tick();
    waiting.recv_timeout(Duration::from_secs(3)).unwrap();
    first.shutdown_detached();
    wait_busy(&source);

    let mut next = coordinator(source.clone());
    let events = next.subscribe();
    let busy = refresh(&next, &events);
    assert!(busy.providers[0].primary.is_none());
    assert_eq!(&*fake.bearers.lock().unwrap(), &["synthetic-a"]);
    home.credential("synthetic-b");
    release.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        let state = refresh(&next, &events);
        if state.providers[0].primary.is_some() {
            assert!(source.visible(&state.providers[0].note));
            break;
        }
        assert!(
            Instant::now() < end,
            "cancelled query did not release its inner gate"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        &*fake.bearers.lock().unwrap(),
        &["synthetic-a", "synthetic-b"]
    );
    assert!(old_events.recv_timeout(Duration::from_millis(200)).is_err());
    next.shutdown();
    source.close();
}

#[test]
fn shutdown_is_nonjoining_and_detached_io_cannot_publish() {
    struct DropAware {
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
        dropped: mpsc::Sender<Option<String>>,
    }
    impl UsageTransport for DropAware {
        fn get_usage(&mut self, _: &str, _: &str) -> Result<UsageResponse, Error> {
            self.entered.send(()).unwrap();
            self.release.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(UsageResponse {
                status: 200,
                body: BODY.into(),
                retry_after: None,
            })
        }
    }
    impl Drop for DropAware {
        fn drop(&mut self) {
            let _ = self
                .dropped
                .send(thread::current().name().map(str::to_owned));
        }
    }
    let home = Scratch::new();
    home.credential("synthetic-a");
    let path = home.0.join(".credentials.json");
    let discover: Discover = Arc::new(move || Ok(path.clone()));
    let (entered, waiting) = mpsc::channel();
    let (release, go) = mpsc::channel();
    let (dropped, observed_drop) = mpsc::channel();
    let source = Arc::new(
        BoundClaude::spawn(Box::new(move |state| {
            Ok(Box::new(ClaudeSource::with_clock(
                MonitoredCredentials::new(discover, state),
                DropAware {
                    entered,
                    release: go,
                    dropped,
                },
                || NOW,
            )))
        }))
        .unwrap(),
    );
    let mut c = coordinator(source.clone());
    let events = c.subscribe();
    c.request_refresh().unwrap();
    c.tick();
    waiting.recv_timeout(Duration::from_secs(3)).unwrap();
    let start = Instant::now();
    source.close();
    c.shutdown_detached();
    assert!(start.elapsed() < Duration::from_secs(1));
    release.send(()).unwrap();
    let drop_thread = observed_drop
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap();
    assert!(drop_thread == "quotra-claude-owner" || drop_thread == "quotra-claude-query");
    assert!(events.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(c.state().providers[0].primary.is_none());
    assert!(source.state.lock().unwrap().published.is_none());
}

fn backend_for_claude(c: Coordinator, source: Arc<BoundClaude>) -> Backend {
    let io = Arc::new(NoIo);
    Backend {
        engine: Engine::LiveBound {
            coordinator: c,
            codex: Arc::new(codex_bound::BoundCodex::system(io.clone())),
            claude: source,
            command: Arc::new(CheckedKey::new(io.clone(), io.clone(), Kind::CommandCode)),
            opencode: Arc::new(CheckedKey::new(io.clone(), io, Kind::OpenCode)),
        },
        credit: credit::Credit::demo(),
    }
}

#[test]
fn credential_read_failures_keep_their_category_and_hide_prior_values() {
    for (mode, previously_succeeded) in [
        ("missing", false), ("invalid", false), ("unsafe", false),
        ("missing", true), ("invalid", true), ("unsafe", true),
    ] {
        let home = Scratch::new();
        let fake = Fake::new(if previously_succeeded {
            vec![Reply::Ok]
        } else {
            vec![]
        });
        let source = fixture(&home, fake.clone());
        let c = coordinator(source.clone());
        let events = c.subscribe();
        let previous = if previously_succeeded {
            home.credential("synthetic-a");
            Some(refresh(&c, &events).providers.remove(0))
        } else {
            None
        };
        let path = home.0.join(".credentials.json");
        if previously_succeeded && mode != "invalid" {
            fs::remove_file(&path).unwrap();
        }
        match mode {
            "missing" => (),
            "invalid" => fs::write(path, b"not json").unwrap(),
            "unsafe" => fs::create_dir(path).unwrap(),
            _ => unreachable!(),
        }
        let state = refresh(&c, &events).providers.remove(0);
        assert_ne!(state.note, crate::KEY_CHANGED);
        if mode == "missing" {
            assert!(!state.linked && state.error.is_none());
            assert_eq!(state.note, MISSING_CREDENTIAL);
        } else if mode == "invalid" {
            assert_eq!(state.error.as_deref(), Some(INVALID_CREDENTIAL));
        } else {
            assert_eq!(state.error.as_deref(), Some(UNSAFE_CREDENTIAL));
        }
        if let Some(previous) = previous {
            assert!(!source.visible(&previous.note));
        }
        let mut backend = backend_for_claude(c, source);
        let row = backend.snapshot().remove(0);
        assert_eq!(row.status, if mode == "missing" { "자격 증명 없음" } else { "조회 오류" });
        assert!(row.primary.is_none() && row.secondary.is_none());
        assert!(row.primary_reset.is_none() && row.secondary_reset.is_none());
        assert_eq!(fake.bearers.lock().unwrap().len(), usize::from(previously_succeeded));
        backend.shutdown();
    }
}

#[test]
fn absent_oauth_fields_only_report_missing_local_credential() {
    for data in [r#"{}"#, r#"{"claudeAiOauth":{}}"#] {
        let home = Scratch::new();
        fs::write(home.0.join(".credentials.json"), data).unwrap();
        let fake = Fake::new(vec![]);
        let source = fixture(&home, fake.clone());
        let c = coordinator(source.clone());
        let events = c.subscribe();
        let failed = refresh(&c, &events);
        assert_eq!(failed.providers[0].note, MISSING_CREDENTIAL);
        assert!(failed.providers[0].error.is_none());
        assert!(fake.bearers.lock().unwrap().is_empty());
        let mut backend = backend_for_claude(c, source);
        let row = backend.snapshot().remove(0);
        assert_eq!(row.status, "자격 증명 없음");
        assert!(row.primary.is_none() && row.secondary.is_none());
        backend.shutdown();
    }
}

#[test]
fn unavailable_source_keeps_unavailable_status() {
    let source = Arc::new(BoundClaude::unavailable_for_test());
    let c = coordinator(source.clone());
    let events = c.subscribe();
    let failed = refresh(&c, &events);
    assert_eq!(failed.providers[0].note, UNAVAILABLE);
    let mut backend = backend_for_claude(c, source);
    let row = backend.snapshot().remove(0);
    assert_eq!(row.status, "조회 불가");
    assert!(row.primary.is_none() && row.secondary.is_none());
    backend.shutdown();
}

#[test]
fn http_error_after_success_is_not_projected_as_loading_or_stale() {
    let home = Scratch::new();
    home.credential("synthetic-a");
    let fake = Fake::new(vec![Reply::Ok, Reply::HttpError]);
    let source = fixture(&home, fake.clone());
    let c = coordinator(source.clone());
    let events = c.subscribe();
    let previous = refresh(&c, &events).providers.remove(0);
    let failed = refresh(&c, &events);
    assert_eq!(failed.providers[0].error.as_deref(), Some(UNVERIFIED_FAILURE));
    assert!(failed.last_sample_at.is_none());
    assert!(!source.visible(&previous.note));
    let mut backend = backend_for_claude(c, source);
    let row = backend.snapshot().remove(0);
    assert_eq!(row.status, "조회 오류");
    assert!(row.primary.is_none() && row.secondary.is_none());
    assert!(row.primary_reset.is_none() && row.secondary_reset.is_none());
    assert_eq!(&*fake.bearers.lock().unwrap(), &["synthetic-a", "synthetic-a"]);
    backend.shutdown();
}

#[test]
fn switched_account_cannot_inherit_unauthorized_error() {
    let home = Scratch::new();
    home.credential("synthetic-a");
    let (entered, waiting) = mpsc::channel();
    let (release, go) = mpsc::channel();
    let fake = Fake::new(vec![Reply::BlockUnauthorized(entered, go), Reply::Ok]);
    let source = fixture(&home, fake.clone());
    let c = coordinator(source.clone());
    let events = c.subscribe();
    c.request_refresh().unwrap();
    c.tick();
    assert_eq!(waiting.recv_timeout(Duration::from_secs(3)).unwrap(), "synthetic-a");
    home.credential("synthetic-b");
    release.send(()).unwrap();
    let first = match events.recv_timeout(Duration::from_secs(3)).unwrap() {
        Event::StateChanged(s) => s.providers[0].clone(),
        _ => panic!("history sampling must be disabled"),
    };
    assert_eq!(first.error.as_deref(), Some(UNVERIFIED_FAILURE));
    assert_eq!(crate::project(&first).status, "조회 오류");
    assert!(first.primary.is_none() && first.secondary.is_none());
    let second = refresh(&c, &events).providers.remove(0);
    assert_eq!(second.note, crate::KEY_CHANGED);
    assert_eq!(crate::project(&second).status, "계정 변경 · 다시 조회");
    assert_eq!(&*fake.bearers.lock().unwrap(), &["synthetic-a"]);
    let third = refresh(&c, &events).providers.remove(0);
    assert!(source.visible(&third.note));
    assert!(third.history_key.is_none());
    assert_eq!(&*fake.bearers.lock().unwrap(), &["synthetic-a", "synthetic-b"]);
    let mut backend = backend_for_claude(c, source);
    backend.shutdown();
}

#[test]
fn http_and_network_errors_are_unverified_and_never_project_stale_values() {
    for reply in [Reply::Unauthorized, Reply::Forbidden, Reply::RateLimited, Reply::NetworkError] {
        let home = Scratch::new();
        home.credential("synthetic-a");
        let fake = Fake::new(vec![Reply::Ok, reply]);
        let source = fixture(&home, fake.clone());
        let c = coordinator(source.clone());
        let events = c.subscribe();
        let old = refresh(&c, &events).providers.remove(0);
        let failed = refresh(&c, &events);
        assert_eq!(failed.providers[0].error.as_deref(), Some(UNVERIFIED_FAILURE));
        assert!(!source.visible(&old.note));
        assert!(failed.last_sample_at.is_none());
        let mut backend = backend_for_claude(c, source);
        let row = backend.snapshot().remove(0);
        assert_eq!(row.status, "조회 오류");
        assert!(row.primary.is_none() && row.secondary.is_none());
        assert!(row.primary_reset.is_none() && row.secondary_reset.is_none());
        assert_eq!(&*fake.bearers.lock().unwrap(), &["synthetic-a", "synthetic-a"]);
        backend.shutdown();
    }
}

#[test]
fn prior_accounts_rate_limit_backoff_is_not_attributed_to_new_account() {
    let home = Scratch::new();
    home.credential("synthetic-a");
    let fake = Fake::new(vec![Reply::RateLimited]);
    let source = fixture(&home, fake.clone());
    let c = coordinator(source.clone());
    let events = c.subscribe();
    let first = refresh(&c, &events);
    assert_eq!(first.providers[0].error.as_deref(), Some(UNVERIFIED_FAILURE));
    home.credential("synthetic-b");
    let second = refresh(&c, &events);
    assert_eq!(second.providers[0].error.as_deref(), Some(UNVERIFIED_FAILURE));
    assert_eq!(&*fake.bearers.lock().unwrap(), &["synthetic-a"]);
    let mut backend = backend_for_claude(c, source);
    let row = backend.snapshot().remove(0);
    assert_eq!(row.status, "조회 오류");
    assert!(row.primary.is_none() && row.secondary.is_none());
    backend.shutdown();
}

#[test]
fn missing_file_after_successful_http_is_not_claimed_as_an_account_change() {
    let home = Scratch::new();
    home.credential("synthetic-a");
    let (entered, waiting) = mpsc::channel();
    let (release, go) = mpsc::channel();
    let fake = Fake::new(vec![Reply::Ok, Reply::Block(entered, go)]);
    let source = fixture(&home, fake.clone());
    let c = coordinator(source.clone());
    let events = c.subscribe();
    let old = refresh(&c, &events).providers.remove(0);
    c.request_refresh().unwrap();
    c.tick();
    waiting.recv_timeout(Duration::from_secs(3)).unwrap();
    fs::remove_file(home.0.join(".credentials.json")).unwrap();
    release.send(()).unwrap();
    let failed = match events.recv_timeout(Duration::from_secs(3)).unwrap() {
        Event::StateChanged(s) => s,
        _ => panic!("history sampling must be disabled"),
    };
    assert_eq!(failed.providers[0].error.as_deref(), Some(UNVERIFIED_FAILURE));
    assert!(!source.visible(&old.note));
    let mut backend = backend_for_claude(c, source);
    let row = backend.snapshot().remove(0);
    assert_eq!(row.status, "조회 오류");
    assert!(row.primary.is_none() && row.secondary.is_none());
    assert_eq!(&*fake.bearers.lock().unwrap(), &["synthetic-a", "synthetic-a"]);
    backend.shutdown();
}

#[test]
fn desktop_precedes_oauth_and_stale_history_falls_back() {
    let home = Scratch::new();
    home.credential("synthetic-b");
    let path = home.0.join("plan-usage-history.json");
    let auth = home.0.join(".credentials.json");
    let fake = Fake::new(vec![Reply::Ok]);
    let client = fake.clone();
    let source = Arc::new(BoundClaude::spawn_with_desktop(Some(path.clone()), Box::new(move |state| {
        let discover: Discover = Arc::new(move || Ok(auth.clone()));
        Ok(Box::new(ClaudeSource::with_clock(
            MonitoredCredentials::new(discover, state), client, || NOW,
        )))
    })).unwrap());
    let mut c = coordinator(source.clone());
    let events = c.subscribe();
    let write = |t:i64| fs::write(&path, serde_json::json!({"version":2,"samples":[
        {"t":t,"org":"12345678-1234-1234-1234-123456789abc","u":{"fh":17,"sd":38}}
    ]}).to_string()).unwrap();
    let time = chrono::Utc::now().timestamp_millis() - 60000;
    write(time);
    let first = refresh(&c, &events);
    let state = &first.providers[0];
    assert!(state.note.starts_with("quotra-desktop-observation-"));
    assert_eq!(state.updated_at.unwrap().timestamp_millis(), time);
    assert_eq!(state.secondary.as_ref().unwrap().used, 0.17);
    assert!(fake.bearers.lock().unwrap().is_empty());
    write(time - 1800000);
    let fallback = refresh(&c, &events);
    assert_eq!(fallback.providers[0].primary.as_ref().unwrap().used, 0.42);
    assert_eq!(fake.bearers.lock().unwrap().len(), 1);
    assert!(!source.visible(&state.note));
    write(time);
    let again = refresh(&c, &events);
    assert!(again.providers[0].note.starts_with("quotra-desktop-observation-"));
    assert_eq!(fake.bearers.lock().unwrap().len(), 1);
    c.shutdown();
}

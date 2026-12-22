use super::*;
use quotra_app_core::{sample, CatalogEntry, ProviderState};
use quotra_claude::{usage::UsageResponse, Error};
use quotra_core::{compute, ForecastStatus, UsageHistory, UsageWindow};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};

const NOW: i64 = 1_800_000_000;
const SETTINGS: &str = "{\"statusLine\":{\"command\":\"user-command\"},\"private\":true}";
const SECRET: &str = "synthetic-token-only";

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        let root = PathBuf::from(
            std::env::var_os("QUOTRA_TEST_SCRATCH_ROOT")
                .expect("set QUOTRA_TEST_SCRATCH_ROOT to an absolute trusted scratch directory"),
        );
        assert!(root.is_absolute() && root.is_dir());
        let path = root.join(format!(
            "quotra-fallback-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("quotra")).unwrap();
        fs::write(path.join("settings.json"), SETTINGS).unwrap();
        let home = Self(path);
        home.credential(SECRET, NOW + 10000);
        home.sample(NOW, NOW + 1000, NOW + 2000);
        home
    }
    fn credential(&self, token: &str, expiry: i64) {
        fs::write(self.0.join(".credentials.json"), json!({"claudeAiOauth":{"accessToken":token,"refreshToken":"synthetic-refresh","expiresAt":expiry * 1000,"scopes":["user:profile"]}}).to_string()).unwrap();
    }
    fn sample(&self, captured: i64, session_reset: i64, weekly_reset: i64) {
        let bytes = fs::read(self.0.join(".credentials.json")).unwrap();
        let data = json!({"captured_at":DateTime::from_timestamp(captured,0).unwrap().to_rfc3339(),
            "credential_fingerprint":quotra_claude::fingerprint(&bytes),
            "five_hour":{"used_percentage":25,"resets_at":session_reset},
            "seven_day":{"used_percentage":60,"resets_at":weekly_reset}});
        self.put(data);
    }
    fn put(&self, data: Value) {
        fs::write(
            self.0.join("quotra/statusline-usage.json"),
            data.to_string(),
        )
        .unwrap();
    }
    fn value(&self) -> Value {
        serde_json::from_slice(&fs::read(self.0.join("quotra/statusline-usage.json")).unwrap())
            .unwrap()
    }
    fn entries(&self) -> Vec<String> {
        fn walk(root: &Path, path: &Path, out: &mut Vec<String>) {
            for item in fs::read_dir(path).unwrap() {
                let item = item.unwrap();
                let p = item.path();
                out.push(p.strip_prefix(root).unwrap().to_string_lossy().to_string());
                if p.is_dir() {
                    walk(root, &p, out);
                }
            }
        }
        let mut result = Vec::new();
        walk(&self.0, &self.0, &mut result);
        result.sort();
        result
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Fake {
    status: u16,
    calls: Arc<AtomicUsize>,
    change: Option<(PathBuf, String)>,
}
impl UsageTransport for Fake {
    fn get_usage(&mut self, _: &str, _: &str) -> Result<UsageResponse, Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some((path, value)) = &self.change {
            fs::write(path, value).unwrap();
        }
        Ok(UsageResponse {
            status: self.status,
            retry_after: Some("180".into()),
            body: if self.status == 200 {
                r#"{"seven_day":{"utilization":42}}"#
            } else {
                "synthetic-secret-body"
            }
            .into(),
        })
    }
}
fn source(home: &Home, status: u16) -> (StatuslineFallbackSource<Fake>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    (
        StatuslineFallbackSource::with_clock(
            &home.0,
            Fake {
                status,
                calls: calls.clone(),
                change: None,
            },
            || NOW,
        )
        .unwrap(),
        calls,
    )
}
fn run<T: UsageTransport + Send + 'static>(
    source: &StatuslineFallbackSource<T>,
) -> Result<ProviderSnapshot, FetchError> {
    source.run(|| false)
}

#[test]
fn widget_reads_claude_code_statusline_and_rotates_the_history_after_a_login_change() {
    let home = Home::new();
    fs::remove_file(home.0.join("quotra/statusline-usage.json")).unwrap();
    let now = Arc::new(std::sync::atomic::AtomicI64::new(NOW));
    let fetch_clock = now.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let source = StatuslineFallbackSource::build(
        home.0.clone(), Fake { status: 200, calls: calls.clone(), change: None },
        move || fetch_clock.load(Ordering::SeqCst), BindingMode::FollowLogin,
    ).unwrap();
    let oauth = run(&source).unwrap();
    assert_eq!(oauth.primary.unwrap().used, 0.42);
    let key = oauth.history_key.unwrap();
    assert!(key.starts_with("claude-local-"));

    now.store(NOW + 60, Ordering::SeqCst);
    let captured = instant(NOW + 60).unwrap();
    Bridge::new(&home.0, "test").unwrap().collect(&json!({
        "session_id":"synthetic-session", "rate_limits":{
            "five_hour":{"used_percentage":23.5,"resets_at":NOW+1000},
            "seven_day":{"used_percentage":44,"resets_at":NOW+2000},
        }
    }).to_string(), captured).unwrap();
    let local = run(&source).unwrap();
    assert_eq!(local.history_key.as_deref(), Some(key.as_str()));
    assert_eq!(local.note.as_deref(), Some(STATUSLINE_NOTE));
    assert_eq!(local.primary.unwrap().used, 0.44);
    assert_eq!(local.secondary.unwrap().used, 0.235);
    assert_eq!(local.captured_at, Some(captured));
    assert_eq!(calls.load(Ordering::SeqCst), 1, "a fresh status line does not call OAuth");

    home.credential("synthetic-next-login", NOW + 10000);
    assert!(matches!(run(&source), Err(FetchError::NotConnected(_))));
    let next = run(&source).unwrap();
    assert_eq!(next.primary.unwrap().used, 0.42);
    assert_ne!(next.history_key.as_deref(), Some(key.as_str()));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn widget_token_rotation_preserves_history_and_new_quota_without_a_network_call() {
    let home = Home::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let source = StatuslineFallbackSource::build(
        home.0.clone(), Fake { status: 403, calls: calls.clone(), change: None },
        || NOW, BindingMode::FollowLogin,
    ).unwrap();
    let bridge = Bridge::new(&home.0, "test").unwrap();
    let owner = json!({"oauthAccount":{
        "accountUuid": "e04ed646-3641-4006-92af-52692dfb30a1",
        "organizationUuid": "dd284148-d9ba-47a4-bb5b-8587a9dbea7f"
    }});
    fs::write(home.0.join(".claude.json"), owner.to_string()).unwrap();
    let mut history = None;
    for (token, pct) in [("synthetic-a", 17), ("synthetic-b", 18)] {
        home.credential(token, NOW + 3600);
        bridge.collect(&json!({"session_id":"same","rate_limits":{
            "five_hour":{"used_percentage":pct,"resets_at":NOW+3600}
        }}).to_string(), instant(NOW).unwrap()).unwrap();
        let result = run(&source).unwrap();
        assert_eq!(result.primary.unwrap().used, pct as f64 / 100.);
        if history.is_some() { assert_eq!(result.history_key, history); }
        history = result.history_key;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn widget_only_displays_cached_data_after_failure_until_each_reset() {
    let home = Home::new();
    home.sample(NOW - 180, NOW - 30, NOW + 60);
    let fake = |status| StatuslineFallbackSource::build(
        home.0.clone(), Fake { status, calls: Arc::new(AtomicUsize::new(0)), change: None },
        || NOW, BindingMode::FollowLogin,
    ).unwrap();
    assert_eq!(run(&fake(200)).unwrap().primary.unwrap().used, 0.42);
    let changing = fake(200);
    run(&changing).unwrap();
    changing.oauth.state.lock().unwrap().transport.status = 403;
    assert!(matches!(run(&changing), Err(FetchError::Failed(_))));
    let cached = run(&fake(403)).unwrap();
    assert_eq!(cached.note.as_deref(), Some(CACHED_NOTE));
    assert_eq!(cached.captured_at, instant(NOW - 180));
    assert_eq!(cached.primary.unwrap().used, 0.6);
    assert!(cached.secondary.is_none());
    assert!(matches!(run(&fake(401)), Err(FetchError::NotConnected(_))));
    home.sample(NOW - 180, NOW - 5, NOW);
    assert!(run(&fake(403)).is_err());
}

#[test]
fn oauth_priority_and_statusline_fallback_preserve_times_and_never_write() {
    let home = Home::new();
    let entries = home.entries();
    let before = fs::read(home.0.join(".credentials.json")).unwrap();
    let sample_before = fs::read(home.0.join("quotra/statusline-usage.json")).unwrap();
    let (oauth, _) = source(&home, 200);
    let primary = run(&oauth).unwrap();
    assert_eq!(primary.primary.unwrap().used, 0.42);
    assert_eq!(primary.captured_at, None);
    let (fallback, _) = source(&home, 403);
    let value = run(&fallback).unwrap();
    assert_eq!(value.primary.as_ref().unwrap().used, 0.60);
    assert_eq!(value.secondary.as_ref().unwrap().used, 0.25);
    assert_eq!(value.primary_label.as_deref(), Some("주간"));
    assert_eq!(value.captured_at.unwrap().timestamp(), NOW);
    assert!(value.note.as_ref().unwrap().contains("OAuth"));
    assert_ne!(primary.history_key, value.history_key);
    assert_ne!(value.history_key, run(&fallback).unwrap().history_key);
    assert_eq!(home.entries(), entries);
    assert_eq!(fs::read(home.0.join(".credentials.json")).unwrap(), before);
    assert_eq!(
        fs::read(home.0.join("quotra/statusline-usage.json")).unwrap(),
        sample_before
    );
    assert_eq!(
        fs::read_to_string(home.0.join("settings.json")).unwrap(),
        SETTINGS
    );
    assert!(!format!("{value:?}").contains(SECRET));
}

#[test]
fn independently_collected_synthetic_sample_is_consumed_read_only() {
    let home = Home::new();
    let bridge = Bridge::new(&home.0, "synthetic-command").unwrap();
    let input = json!({
        "session_id": "synthetic-session",
        "rate_limits": {
            "five_hour": {"used_percentage": 31, "resets_at": NOW + 300},
            "seven_day": {"used_percentage": 72, "resets_at": NOW + 600}
        }
    });
    bridge
        .collect(&input.to_string(), instant(NOW).unwrap())
        .unwrap();
    let sample = fs::read(home.0.join("quotra/statusline-usage.json")).unwrap();
    let entries = home.entries();
    let (source, calls) = source(&home, 403);
    let result = run(&source).unwrap();
    assert_eq!(result.primary.unwrap().used, 0.72);
    assert_eq!(result.secondary.unwrap().used, 0.31);
    assert_eq!(result.captured_at.unwrap().timestamp(), NOW);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        fs::read(home.0.join("quotra/statusline-usage.json")).unwrap(),
        sample
    );
    assert_eq!(home.entries(), entries);
    assert_eq!(
        fs::read_to_string(home.0.join("settings.json")).unwrap(),
        SETTINGS
    );
}

#[test]
fn construction_rejects_relative_home_and_oauth_success_does_not_need_sample() {
    let calls = Arc::new(AtomicUsize::new(0));
    let fake = || Fake {
        status: 200,
        calls: calls.clone(),
        change: None,
    };
    assert!(StatuslineFallbackSource::with_clock("relative-home", fake(), || NOW).is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let home = Home::new();
    fs::write(
        home.0.join("quotra/statusline-usage.json"),
        "not a valid sample",
    )
    .unwrap();
    let source = StatuslineFallbackSource::with_clock(&home.0, fake(), || NOW).unwrap();
    assert_eq!(run(&source).unwrap().primary.unwrap().used, 0.42);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn expired_oauth_is_allowed_only_with_bound_fresh_sample() {
    let home = Home::new();
    home.credential(SECRET, NOW - 1);
    home.sample(NOW, NOW + 300, NOW + 600);
    let (source, calls) = source(&home, 200);
    assert_eq!(run(&source).unwrap().primary.unwrap().used, 0.6);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    home.sample(NOW - 121, NOW + 300, NOW + 600);
    assert!(matches!(run(&source), Err(FetchError::Failed(s)) if s.contains("refresh")));
}

#[test]
fn mismatch_stale_future_expired_corrupt_missing_and_oversized_fail_closed() {
    let home = Home::new();
    let (source, _) = source(&home, 403);
    let assert_failure =
        || assert!(matches!(run(&source), Err(FetchError::Failed(s)) if s.contains("403")));
    home.credential("different-synthetic-account", NOW + 10000);
    assert_failure();
    home.sample(NOW - 121, NOW + 300, NOW + 600);
    assert_failure();
    home.sample(NOW + 6, NOW + 300, NOW + 600);
    assert_failure();
    home.sample(NOW, NOW, NOW);
    assert_failure();
    home.sample(NOW, NOW + 300, NOW);
    let value = run(&source).unwrap();
    assert_eq!(value.primary_label.as_deref(), Some("5시간"));
    assert!(value.secondary.is_none());
    home.sample(NOW, NOW + 300, NOW + 600);
    let mut invalid = home.value();
    invalid["five_hour"]["used_percentage"] = json!(101);
    invalid["seven_day"]["used_percentage"] = json!(-1);
    home.put(invalid);
    assert_failure();
    fs::write(home.0.join("quotra/statusline-usage.json"), "{bad private").unwrap();
    assert_failure();
    fs::write(
        home.0.join("quotra/statusline-usage.json"),
        vec![b'x'; 16_385],
    )
    .unwrap();
    assert_failure();
    fs::remove_file(home.0.join("quotra/statusline-usage.json")).unwrap();
    assert_failure();
    fs::write(home.0.join(".credentials.json"), "broken synthetic secret").unwrap();
    assert_eq!(run(&source), Err(binding_failed()));
    fs::remove_file(home.0.join(".credentials.json")).unwrap();
    assert_eq!(run(&source), Err(binding_failed()));
}

#[test]
fn freshness_boundaries_and_final_clock_recheck() {
    let home = Home::new();
    let (source, _) = source(&home, 403);
    home.sample(NOW - 120, NOW + 300, NOW + 600);
    assert!(run(&source).is_ok());
    home.sample(NOW + 5, NOW + 300, NOW + 600);
    assert!(run(&source).is_ok());
    home.sample(NOW, NOW + 300, NOW + 600);
    let n = Arc::new(AtomicUsize::new(0));
    let clock = n.clone();
    let late = StatuslineFallbackSource::with_clock(
        &home.0,
        Fake {
            status: 403,
            calls: Arc::new(AtomicUsize::new(0)),
            change: None,
        },
        move || {
            if clock.fetch_add(1, Ordering::SeqCst) < 2 {
                NOW
            } else {
                NOW + 121
            }
        },
    )
    .unwrap();
    assert!(matches!(run(&late), Err(FetchError::Failed(s)) if s.contains("403")));
}

#[test]
fn switched_credentials_during_success_and_failure_cannot_fallback() {
    for status in [200, 401, 403, 429] {
        let home = Home::new();
        let changed = json!({"claudeAiOauth":{"accessToken":"other-account"}}).to_string();
        let source = StatuslineFallbackSource::with_clock(
            &home.0,
            Fake {
                status,
                calls: Arc::new(AtomicUsize::new(0)),
                change: Some((home.0.join(".credentials.json"), changed)),
            },
            || NOW,
        )
        .unwrap();
        assert!(matches!(run(&source), Err(FetchError::NotConnected(_))));
    }
}

#[test]
fn rate_limit_is_retained_and_401_failure_keeps_original_semantics_without_sample() {
    let home = Home::new();
    let (rate, calls) = source(&home, 429);
    assert!(run(&rate).is_ok());
    assert!(run(&rate).is_ok());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    fs::remove_file(home.0.join("quotra/statusline-usage.json")).unwrap();
    assert!(matches!(run(&rate), Err(FetchError::Failed(s)) if s.contains("rate limited")));
    let (unauth, _) = source(&home, 401);
    assert!(matches!(run(&unauth), Err(FetchError::NotConnected(_))));
    let (forbidden, _) = source(&home, 403);
    let err = run(&forbidden).unwrap_err();
    assert!(matches!(&err, FetchError::Failed(s) if s.contains("403")));
    assert!(!format!("{err:?}").contains("secret"));
}

#[test]
fn cancellation_and_busy_never_publish_a_fallback() {
    use std::{
        sync::mpsc,
        time::{Duration as StdDuration, Instant},
    };
    struct Blocked {
        started: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
        calls: Arc<AtomicUsize>,
    }
    impl UsageTransport for Blocked {
        fn get_usage(&mut self, _: &str, _: &str) -> Result<UsageResponse, Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.started.send(()).unwrap();
            self.release.recv().unwrap();
            Ok(UsageResponse {
                status: 429,
                retry_after: Some("180".into()),
                body: String::new(),
            })
        }
    }
    let home = Home::new();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let source = StatuslineFallbackSource::with_clock(
        &home.0,
        Blocked {
            started: started_tx,
            release: release_rx,
            calls: calls.clone(),
        },
        || NOW,
    )
    .unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let clone = source.clone();
    let join = thread::spawn(move || clone.run(move || flag.load(Ordering::SeqCst)));
    started_rx.recv_timeout(StdDuration::from_secs(3)).unwrap();
    cancel.store(true, Ordering::SeqCst);
    assert_eq!(
        join.join().unwrap(),
        Err(FetchError::Failed(CANCELLED.into()))
    );
    assert_eq!(run(&source), Err(FetchError::Failed(BUSY.into())));
    release_tx.send(()).unwrap();
    let deadline = Instant::now() + StdDuration::from_secs(3);
    loop {
        match run(&source) {
            Ok(v) => {
                assert_eq!(v.primary.unwrap().used, 0.6);
                break;
            }
            Err(FetchError::Failed(s)) if s == BUSY && Instant::now() < deadline => {
                thread::yield_now()
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1); // late 429 kept its backoff
}

#[test]
fn matching_token_but_changed_credential_bytes_cannot_silently_rebind() {
    let home = Home::new();
    let (source, _) = source(&home, 403);
    assert!(run(&source).is_ok());
    let path = home.0.join(".credentials.json");
    let mut changed: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    changed["claudeAiOauth"]["subscriptionType"] = json!("max");
    fs::write(path, changed.to_string()).unwrap();
    home.sample(NOW, NOW + 300, NOW + 600);
    assert_eq!(run(&source), Err(binding_failed()));
}

#[test]
fn missing_scope_can_use_bound_sample_without_oauth_request() {
    let home = Home::new();
    let path = home.0.join(".credentials.json");
    let mut changed: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    changed["claudeAiOauth"]["scopes"] = json!(["user:inference"]);
    fs::write(path, changed.to_string()).unwrap();
    home.sample(NOW, NOW + 300, NOW + 600);
    let (source, calls) = source(&home, 200);
    assert_eq!(run(&source).unwrap().primary.unwrap().used, 0.6);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn switching_between_polls_requires_a_new_source_even_with_a_new_matching_sample() {
    let home = Home::new();
    let (old, calls) = source(&home, 403);
    assert!(run(&old).is_ok());
    home.credential("other-account", NOW + 10000);
    home.sample(NOW, NOW + 300, NOW + 600);
    assert_eq!(run(&old), Err(binding_failed()));
    assert_eq!(run(&old.clone()), Err(binding_failed()));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let (new, _) = source(&home, 403);
    assert!(run(&new).is_ok());
}

#[test]
fn observed_switch_and_reversion_permanently_revokes_all_clones() {
    let home = Home::new();
    let path = home.0.join(".credentials.json");
    let original = fs::read(&path).unwrap();
    let (old, calls) = source(&home, 403);
    let clone = old.clone();
    assert!(run(&old).is_ok());
    home.credential("other-account", NOW + 10000);
    home.sample(NOW, NOW + 300, NOW + 600);
    assert_eq!(run(&clone), Err(binding_failed()));
    fs::write(&path, original).unwrap();
    home.sample(NOW, NOW + 300, NOW + 600);
    assert_eq!(run(&old), Err(binding_failed()));
    assert_eq!(run(&clone), Err(binding_failed()));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let (replacement, _) = source(&home, 403);
    assert!(run(&replacement).is_ok());
}

#[test]
fn lost_established_binding_stays_revoked_after_file_is_restored() {
    for corrupt in [false, true] {
        let home = Home::new();
        let path = home.0.join(".credentials.json");
        let original = fs::read(&path).unwrap();
        let (source, calls) = source(&home, 403);
        assert!(run(&source).is_ok());
        if corrupt {
            fs::write(&path, "invalid synthetic credential").unwrap();
        } else {
            fs::remove_file(&path).unwrap();
        }
        assert_eq!(run(&source), Err(binding_failed()));
        fs::write(&path, original).unwrap();
        assert_eq!(run(&source), Err(binding_failed()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn observed_inflight_switch_cannot_revive_after_reversion() {
    for status in [200, 401, 403, 429] {
        let home = Home::new();
        let path = home.0.join(".credentials.json");
        let original = fs::read(&path).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let source = StatuslineFallbackSource::with_clock(
            &home.0,
            Fake {
                status,
                calls: calls.clone(),
                change: Some((
                    path.clone(),
                    json!({"claudeAiOauth":{"accessToken":"other-account"}}).to_string(),
                )),
            },
            || NOW,
        )
        .unwrap();
        assert!(matches!(run(&source), Err(FetchError::NotConnected(_))));
        fs::write(&path, original).unwrap();
        assert_eq!(run(&source.clone()), Err(binding_failed()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn cancellation_still_latches_an_observed_inflight_switch() {
    use std::{
        sync::mpsc,
        time::{Duration as StdDuration, Instant},
    };
    struct Blocked {
        started: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
        calls: Arc<AtomicUsize>,
    }
    impl UsageTransport for Blocked {
        fn get_usage(&mut self, _: &str, _: &str) -> Result<UsageResponse, Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.started.send(()).unwrap();
            self.release
                .recv_timeout(StdDuration::from_secs(5))
                .unwrap();
            Ok(UsageResponse {
                status: 403,
                retry_after: None,
                body: String::new(),
            })
        }
    }
    let home = Home::new();
    let path = home.0.join(".credentials.json");
    let original = fs::read(&path).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let source = StatuslineFallbackSource::with_clock(
        &home.0,
        Blocked {
            started: started_tx,
            release: release_rx,
            calls: calls.clone(),
        },
        || NOW,
    )
    .unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let clone = source.clone();
    let thread = thread::spawn(move || clone.run(move || flag.load(Ordering::SeqCst)));
    started_rx.recv_timeout(StdDuration::from_secs(3)).unwrap();
    home.credential("other-account", NOW + 10000);
    cancelled.store(true, Ordering::SeqCst);
    assert_eq!(
        thread.join().unwrap(),
        Err(FetchError::Failed(CANCELLED.into()))
    );
    let deadline = Instant::now() + StdDuration::from_secs(3);
    loop {
        match run(&source) {
            Err(FetchError::Failed(s)) if s == BUSY && Instant::now() < deadline => {
                thread::yield_now()
            }
            result => {
                assert_eq!(result, Err(binding_failed()));
                break;
            }
        }
    }
    fs::write(path, original).unwrap();
    assert_eq!(run(&source), Err(binding_failed()));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    release_tx.send(()).unwrap();
}

#[test]
fn absent_unbound_credential_can_be_supplied_later() {
    let home = Home::new();
    let path = home.0.join(".credentials.json");
    let original = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let (source, calls) = source(&home, 403);
    assert_eq!(run(&source), Err(binding_failed()));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    fs::write(path, original).unwrap();
    assert!(run(&source).is_ok());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn bridge_io_failure_revokes_bound_source() {
    let home = Home::new();
    let path = home.0.join("quotra/statusline-usage.json");
    let original = fs::read(&path).unwrap();
    let (source, calls) = source(&home, 403);
    assert!(run(&source).is_ok());
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert_eq!(run(&source), Err(binding_failed()));
    fs::remove_dir(&path).unwrap();
    fs::write(path, original).unwrap();
    assert_eq!(run(&source), Err(binding_failed()));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn coordinator_applies_fallback_then_clears_on_external_switch() {
    use quotra_runtime::{Coordinator, Event, SystemClock};
    use std::time::{Duration as StdDuration, Instant};
    let home = Home::new();
    let now = Utc::now().timestamp();
    home.credential(SECRET, now + 10000);
    home.sample(now, now + 300, now + 600);
    let credential_path = home.0.join(".credentials.json");
    let original = fs::read(&credential_path).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let source: Arc<dyn UsageSource> = Arc::new(
        StatuslineFallbackSource::with_transport(
            &home.0,
            Fake {
                status: 403,
                calls: calls.clone(),
                change: None,
            },
        )
        .unwrap(),
    );
    let mut runtime = Coordinator::new(
        vec![CatalogEntry {
            id: "claude".into(),
            ..Default::default()
        }],
        vec![("claude".into(), source)],
        Arc::new(UsageHistory::new()),
        Arc::new(SystemClock::default()),
    )
    .unwrap();
    let events = runtime.subscribe();
    runtime.start().unwrap();
    let deadline = Instant::now() + StdDuration::from_secs(5);
    let first = loop {
        if let Event::StateChanged(s) = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
        {
            if s.providers[0].primary.is_some() {
                break s;
            }
        }
    };
    assert_eq!(first.providers[0].primary.as_ref().unwrap().used, 0.6);
    assert_eq!(first.providers[0].updated_at.unwrap().timestamp(), now);
    // Runtime preserves a last-good observation for an ordinary Failed result.
    home.sample(now - 121, now + 300, now + 600);
    runtime.request_refresh().unwrap();
    loop {
        if let Event::StateChanged(s) = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
        {
            if s.providers[0].error.is_some() {
                assert_eq!(s.providers[0].primary.as_ref().unwrap().used, 0.6);
                break;
            }
        }
    }
    home.credential("other-account", now + 10000);
    home.sample(now, now + 300, now + 600);
    runtime.request_refresh().unwrap();
    loop {
        if let Event::StateChanged(s) = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
        {
            if !s.providers[0].linked {
                assert!(s.providers[0].primary.is_none());
                assert!(s.providers[0].history_key.is_none());
                break;
            }
        }
    }
    // Once the coordinator has observed a switch, reverting the file and
    // refreshing must not reconnect the old source or publish the old sample.
    fs::write(&credential_path, original).unwrap();
    home.sample(now, now + 300, now + 600);
    let prior_calls = calls.load(Ordering::SeqCst);
    runtime.request_refresh().unwrap();
    loop {
        if let Event::StateChanged(s) = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
        {
            assert!(!s.providers[0].linked);
            assert!(s.providers[0].primary.is_none());
            assert!(s.providers[0].history_key.is_none());
            break;
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), prior_calls);
    runtime.shutdown();
}

#[test]
fn runtime_sampler_never_joins_successes_or_produces_forecasts() {
    let home = Home::new();
    let (oauth, _) = source(&home, 200);
    let (fallback, _) = source(&home, 403);
    let history = UsageHistory::new();
    let mut state = ProviderState::new(
        CatalogEntry {
            id: "claude".into(),
            ..Default::default()
        },
        true,
    );
    let now = DateTime::from_timestamp(NOW, 0).unwrap();
    let values = [
        run(&oauth).unwrap(),
        run(&fallback).unwrap(),
        run(&fallback).unwrap(),
    ];
    let keys: Vec<_> = values
        .iter()
        .map(|v| v.history_key.clone().unwrap())
        .collect();
    for value in values {
        assert!(state.apply(state.revision(), value, now));
        for _ in 0..3 {
            sample(&history, &[state.clone()], now);
        }
    }
    assert_ne!(keys[0], keys[1]);
    assert_ne!(keys[1], keys[2]);
    for key in &keys {
        let points = history.points(key, UsageWindow::Primary);
        assert_eq!(points.len(), 1);
        assert_eq!(
            compute(&points, 0.5, now.fixed_offset(), None, None).status,
            ForecastStatus::Collecting
        );
    }
}

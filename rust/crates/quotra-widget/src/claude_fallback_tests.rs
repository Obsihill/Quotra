//! Synthetic widget-level fallback integration; never registered in production.
use super::*;
use quotra_claude_source::StatuslineFallbackSource;
use quotra_core::UsageWindow;
use quotra_runtime::{Event, StateView};
use serde_json::json;
use std::{fs, sync::{mpsc, atomic::AtomicUsize}, time::Instant};

const NOW: i64 = 1_700_000_000;
static NEXT_HOME: AtomicUsize = AtomicUsize::new(0);

struct Home(PathBuf);
impl Home {
    fn new(token: &str, weekly: u32) -> Self {
        let root = PathBuf::from(std::env::var_os("TMPDIR").expect("set TMPDIR to an isolated scratch directory"));
        assert!(root.is_absolute() && root.is_dir());
        let path = root.join(format!("quotra-widget-fallback-{}-{}", std::process::id(), NEXT_HOME.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("quotra")).unwrap();
        let credential = json!({"claudeAiOauth":{"accessToken":token,"expiresAt":(NOW + 10000) * 1000,"scopes":["user:profile"]}}).to_string();
        fs::write(path.join(".credentials.json"), &credential).unwrap();

        let sample = json!({"captured_at":DateTime::from_timestamp(NOW, 0).unwrap().to_rfc3339(),
            "credential_fingerprint":quotra_claude::fingerprint(credential.as_bytes()),
            "five_hour":{"used_percentage":25,"resets_at":NOW + 300},
            "seven_day":{"used_percentage":weekly,"resets_at":NOW + 600}});
        fs::write(path.join("quotra/statusline-usage.json"), sample.to_string()).unwrap();
        Self(path)
    }
    fn files(&self) -> Vec<(String, Vec<u8>)> {
        [".credentials.json", "quotra/statusline-usage.json"].iter()
            .map(|name| (name.to_string(), fs::read(self.0.join(name)).unwrap())).collect()
    }
    fn assert_no_extra_files(&self) {
        assert_eq!(fs::read_dir(&self.0).unwrap().count(), 2);
        assert_eq!(fs::read_dir(self.0.join("quotra")).unwrap().count(), 1);
        assert!(!self.0.join("settings.json").exists());
    }
}
impl Drop for Home { fn drop(&mut self) { fs::remove_dir_all(&self.0).unwrap(); } }

struct Forbidden {
    calls: usize,
    block_second: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
}
impl UsageTransport for Forbidden {
    fn get_usage(&mut self, _: &str, _: &str) -> Result<UsageResponse, ClaudeError> {
        self.calls += 1;
        if self.calls == 2 {
            if let Some((started, release)) = &self.block_second {
                started.send(()).unwrap();
                release.recv_timeout(Duration::from_secs(10)).unwrap();
            }
        }
        Ok(UsageResponse { status: 403, body: "synthetic-private-body".into(), retry_after: None })
    }
}
fn fallback(home: &Home, transport: Forbidden) -> Arc<dyn UsageSource> {
    Arc::new(StatuslineFallbackSource::with_clock(&home.0, transport, || NOW).unwrap())
}
fn wait_for(rx: &mpsc::Receiver<Event>, expected: f64, forbid: Option<f64>) -> StateView {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Event::StateChanged(state) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("synthetic fallback did not finish") {
            let p = &state.providers[0];
            if let Some(used) = p.primary.as_ref().map(|v| v.used) {
                assert!(forbid.is_none_or(|v| (used - v).abs() > 1e-9), "invalidated fallback was published");
                if (used - expected).abs() < 1e-9 { return state; }
            }
            assert!(p.error.is_none(), "unexpected synthetic error");
        }
    }
}

#[test]
fn fallback_replacement_rejects_inflight_results_and_keeps_histories_distinct() {
    let a = Home::new("synthetic-account-a", 60);
    let b = Home::new("synthetic-account-b", 80);
    let a_files = a.files(); let b_files = b.files();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let old = fallback(&a, Forbidden { calls: 0, block_second: Some((started_tx, release_rx)) });
    let replacement = fallback(&b, Forbidden { calls: 0, block_second: None });
    let catalog = vec![CatalogEntry { id: "claude".into(), ..Default::default() }];
    let mut sources = Vec::new();
    add_claude(&catalog, &mut sources, old, true);
    let history = Arc::new(UsageHistory::new());
    let mut runtime = Coordinator::new(catalog, sources, history.clone(), Arc::new(SyntheticClock::new())).unwrap();
    let events = runtime.subscribe();
    runtime.start().unwrap();
    let first = wait_for(&events, 0.6, None);
    let old_state = &first.providers[0];
    let old_key = old_state.history_key().to_owned();
    assert_eq!(old_state.updated_at.unwrap().timestamp(), NOW);
    assert_eq!(old_state.secondary.as_ref().unwrap().used, 0.25);
    assert!(crate::card_text(old_state, true).0.contains("40%"));
    let model = crate::gauge::model(old_state, true, DateTime::from_timestamp(NOW, 0).unwrap().fixed_offset());
    assert_eq!(model.primary.used, Some(0.6));
    assert_eq!(model.secondary.used, Some(0.25));
    assert_eq!(crate::forecast::production_model(old_state, &history, DateTime::from_timestamp(NOW, 0).unwrap().fixed_offset()).default_text, "예측 미지원");
    assert!(quotra_app_core::sample(&history, &first.providers, DateTime::from_timestamp(NOW, 0).unwrap()));

    runtime.request_refresh().unwrap();
    started_rx.recv_timeout(Duration::from_secs(5)).expect("old synthetic request did not start");
    runtime.set_source("claude", Some(wrap_smoke_source("claude", replacement))).unwrap();
    assert!(runtime.state().providers[0].primary.is_none());
    let after_invalidation = runtime.subscribe();
    release_tx.send(()).unwrap();
    let second = wait_for(&after_invalidation, 0.8, Some(0.6));
    let new_key = second.providers[0].history_key().to_owned();
    assert_ne!(old_key, new_key, "replacing a widget source must not reuse a history key");
    assert!(quotra_app_core::sample(&history, &second.providers, DateTime::from_timestamp(NOW, 0).unwrap()));
    assert_eq!(history.points(&old_key, UsageWindow::Primary).len(), 1);
    assert_eq!(history.points(&new_key, UsageWindow::Primary).len(), 1);
    assert_eq!(history.points(&old_key, UsageWindow::Primary)[0].used, 0.6);
    assert_eq!(history.points(&new_key, UsageWindow::Primary)[0].used, 0.8);
    assert!(!format!("{second:?}").contains("synthetic-account"));
    runtime.shutdown();
    assert_eq!(a.files(), a_files); assert_eq!(b.files(), b_files);
    a.assert_no_extra_files(); b.assert_no_extra_files();
}

#[test]
fn stale_fallback_retains_warned_values_and_changed_credentials_disconnect() {
    let a = Home::new("synthetic-account-a", 60);
    let b = Home::new("synthetic-account-b", 80);
    let catalog = vec![CatalogEntry { id: "claude".into(), ..Default::default() }];
    let mut sources = Vec::new();
    add_claude(&catalog, &mut sources, fallback(&a, Forbidden { calls: 0, block_second: None }), true);
    let history = Arc::new(UsageHistory::new());
    let mut runtime = Coordinator::new(catalog, sources, history, Arc::new(SyntheticClock::new())).unwrap();
    let events = runtime.subscribe(); runtime.start().unwrap();
    let first = wait_for(&events, 0.6, None);
    let old_key = first.providers[0].history_key().to_owned();
    // Merely rendering later does not age out or warn on the last success.
    let late = DateTime::from_timestamp(NOW + 121, 0).unwrap().fixed_offset();
    assert_eq!(crate::card_text(&first.providers[0], true).2, "연결됨");
    assert_eq!(crate::gauge::model(&first.providers[0], true, late).primary.used, Some(0.6));
    let sample_path = a.0.join("quotra/statusline-usage.json");
    let mut sample: serde_json::Value = serde_json::from_slice(&fs::read(&sample_path).unwrap()).unwrap();
    sample["captured_at"] = json!(DateTime::from_timestamp(NOW - 121, 0).unwrap().to_rfc3339());
    fs::write(&sample_path, sample.to_string()).unwrap(); // test fixture, not the source
    let before = a.files();
    runtime.request_refresh().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let failed = loop {
        if let Event::StateChanged(state) = events.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap() {
            if state.providers[0].error.is_some() { break state; }
        }
    };
    let state = &failed.providers[0];
    assert_eq!(state.primary.as_ref().unwrap().used, 0.6);
    assert_eq!(state.updated_at.unwrap().timestamp(), NOW);
    assert_eq!(state.history_key(), old_key);
    assert_eq!(crate::card_text(state, true).2, "조회 오류 · 이전 값일 수 있음");
    assert!(!quotra_app_core::sample(&UsageHistory::new(), &failed.providers, DateTime::from_timestamp(NOW, 0).unwrap()));
    assert_eq!(a.files(), before);

    // The fixture simulates an externally changed credential and matching sample.
    fs::write(a.0.join(".credentials.json"), fs::read(b.0.join(".credentials.json")).unwrap()).unwrap();
    fs::write(&sample_path, fs::read(b.0.join("quotra/statusline-usage.json")).unwrap()).unwrap();
    let before = a.files();
    runtime.request_refresh().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Event::StateChanged(state) = events.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap() {
            if !state.providers[0].linked {
                assert!(state.providers[0].primary.is_none());
                assert!(state.providers[0].history_key.is_none());
                break;
            }
        }
    }
    runtime.shutdown();
    assert_eq!(a.files(), before);
    a.assert_no_extra_files(); b.assert_no_extra_files();
}

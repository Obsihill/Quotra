//! Offline regressions documenting what the current runtime cannot prove.
//! All accounts, clocks, observations, and sources here are synthetic.
use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use quotra_app_core::{sample, CatalogEntry, ProviderState};
use quotra_core::{compute, ForecastStatus, UsageHistory, UsageWindow};
use quotra_providers::{ProviderSnapshot, WindowUsage};
use quotra_runtime::{CancellationToken, Clock, Coordinator, Event, FetchError, UsageSource};
use std::{
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};

fn time(minutes: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() + ChronoDuration::minutes(minutes)
}

fn catalog() -> CatalogEntry {
    CatalogEntry {
        id: "synthetic-provider".into(),
        ..Default::default()
    }
}

fn snapshot(used: f64) -> ProviderSnapshot {
    ProviderSnapshot {
        primary: Some(WindowUsage {
            used,
            resets_at: None,
        }),
        history_key: None,
        ..Default::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Account {
    A,
    B,
}

struct FixedClock;
impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        time(0)
    }
    fn monotonic(&self) -> Duration {
        Duration::ZERO
    }
}

struct GatedSource {
    current: Arc<Mutex<Account>>,
    started: mpsc::Sender<Account>,
    capture: Mutex<mpsc::Receiver<()>>,
    captured: mpsc::Sender<Account>,
    finish: Mutex<mpsc::Receiver<()>>,
}
impl UsageSource for GatedSource {
    fn fetch(&self, _: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
        self.started.send(*self.current.lock().unwrap()).unwrap();
        self.capture
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| FetchError::Failed("synthetic capture gate timed out".into()))?;
        let owner = *self.current.lock().unwrap();
        self.captured.send(owner).unwrap();
        self.finish
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| FetchError::Failed("synthetic finish gate timed out".into()))?;
        Ok(snapshot(if owner == Account::A { 0.2 } else { 0.9 }))
    }
}

#[test]
fn unreported_account_aba_is_invisible_to_real_coordinator_without_sampling() {
    let account = Arc::new(Mutex::new(Account::A));
    let (started_tx, started_rx) = mpsc::channel();
    let (capture_tx, capture_rx) = mpsc::channel();
    let (captured_tx, captured_rx) = mpsc::channel();
    let (finish_tx, finish_rx) = mpsc::channel();
    let source = Arc::new(GatedSource {
        current: account.clone(),
        started: started_tx,
        capture: Mutex::new(capture_rx),
        captured: captured_tx,
        finish: Mutex::new(finish_rx),
    });
    let mut coordinator = Coordinator::new_without_sampling(
        vec![catalog()],
        vec![("synthetic-provider".into(), source)],
        Arc::new(FixedClock),
    )
    .unwrap();
    let events = coordinator.subscribe();
    coordinator.tick();
    assert_eq!(
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        Account::A
    );
    *account.lock().unwrap() = Account::B;
    capture_tx.send(()).unwrap();
    assert_eq!(
        captured_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        Account::B
    );
    *account.lock().unwrap() = Account::A;
    finish_tx.send(()).unwrap();
    let Event::StateChanged(view) = events.recv_timeout(Duration::from_secs(5)).unwrap() else {
        panic!("sampling must remain disabled");
    };
    assert_eq!(*account.lock().unwrap(), Account::A);
    assert_eq!(view.providers[0].revision(), 0);
    assert_eq!(view.providers[0].primary.as_ref().unwrap().used, 0.9);
    assert!(view.providers[0].history_key.is_none());
    assert!(view.last_sample_at.is_none());
    coordinator.shutdown();
    assert!(events
        .try_iter()
        .all(|event| !matches!(event, Event::Sampled(_))));
}

#[test]
fn legacy_provider_fallback_mixes_synthetic_accounts_even_after_clear() {
    // Direct app-core calls into fresh in-memory history, not the production widget.
    // This is a negative regression: it records the legacy hazard, not a remedy.
    let history = UsageHistory::new();
    let mut state = ProviderState::new(catalog(), true);
    assert!(state.apply(state.revision(), snapshot(0.2), time(0)));
    assert!(sample(&history, &[state.clone()], time(0)));
    state.clear_values(); // Explicitly signalled transition still leaves old history.
    assert!(state.apply(state.revision(), snapshot(0.3), time(10)));
    assert!(sample(&history, &[state], time(10)));
    let points = history.points("synthetic-provider", UsageWindow::Primary);
    assert_eq!(points.len(), 2);
    assert_eq!((points[0].used, points[1].used), (0.2, 0.3));
    let forecast = compute(&points, 0.3, time(10).fixed_offset(), None, None);
    assert_eq!(forecast.status, ForecastStatus::Depleting);
    assert_eq!(forecast.sample_count, 2);
}

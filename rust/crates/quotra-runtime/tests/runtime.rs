use chrono::{Duration as ChronoDuration, TimeZone, Utc};
use quotra_app_core::CatalogEntry;
use quotra_core::{UsageHistory, UsageWindow};
use quotra_providers::{ProviderSnapshot, WindowUsage};
use quotra_runtime::{
    CancellationToken, Clock, Coordinator, Event, FetchError, StateView, UsageSource,
};
use std::{
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

#[derive(Default)]
struct FakeClock(AtomicU64);
impl FakeClock {
    fn set(&self, secs: u64) {
        self.0.store(secs, Ordering::SeqCst);
    }
}
impl Clock for FakeClock {
    fn now(&self) -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
            + ChronoDuration::seconds(self.0.load(Ordering::SeqCst) as i64)
    }
    fn monotonic(&self) -> Duration {
        Duration::from_secs(self.0.load(Ordering::SeqCst))
    }
}
struct Source<F>(F);
impl<F> UsageSource for Source<F>
where
    F: Fn(&CancellationToken) -> Result<ProviderSnapshot, FetchError> + Send + Sync + 'static,
{
    fn fetch(&self, cancel: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
        (self.0)(cancel)
    }
}
fn source<F>(f: F) -> Arc<dyn UsageSource>
where
    F: Fn(&CancellationToken) -> Result<ProviderSnapshot, FetchError> + Send + Sync + 'static,
{
    Arc::new(Source(f))
}
fn entry(id: &str) -> CatalogEntry {
    CatalogEntry {
        id: id.into(),
        plan: "catalog plan".into(),
        note: "catalog note".into(),
        ..Default::default()
    }
}
fn snapshot(value: f64) -> ProviderSnapshot {
    ProviderSnapshot {
        primary: Some(WindowUsage {
            used: value,
            resets_at: None,
        }),
        history_key: Some("scope".into()),
        ..Default::default()
    }
}
fn wait_event(rx: &mpsc::Receiver<Event>, mut predicate: impl FnMut(&Event) -> bool) -> Event {
    let end = Instant::now() + Duration::from_secs(4);
    loop {
        let e = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .expect("expected event");
        if predicate(&e) {
            return e;
        }
    }
}
fn changed(rx: &mpsc::Receiver<Event>, predicate: impl Fn(&StateView) -> bool) -> StateView {
    match wait_event(rx, |e| matches!(e, Event::StateChanged(v) if predicate(v))) {
        Event::StateChanged(v) => v,
        _ => unreachable!(),
    }
}
fn ready_signal(tx: &mpsc::Sender<()>, cancel: &CancellationToken, release: &mpsc::Receiver<()>) {
    tx.send(()).unwrap();
    while !cancel.is_cancelled() {
        if release.recv_timeout(Duration::from_millis(10)).is_ok() {
            break;
        }
    }
}

#[test]
fn parallel_isolated_fetches_and_no_per_provider_overlap() {
    let clock = Arc::new(FakeClock::default());
    let history = Arc::new(UsageHistory::new());
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let slow = source(move |cancel| {
        count.fetch_add(1, Ordering::SeqCst);
        ready_signal(&started_tx, cancel, &release_rx.lock().unwrap());
        Ok(snapshot(0.8))
    });
    let fast = source(|_| Err(FetchError::Failed("timeout".into())));
    let mut c = Coordinator::new(
        vec![entry("slow"), entry("fast")],
        vec![("slow".into(), slow), ("FAST".into(), fast)],
        history,
        clock.clone(),
    )
    .unwrap();
    let rx = c.subscribe();
    c.tick();
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let view = changed(&rx, |v| v.providers[1].error.as_deref() == Some("timeout"));
    assert!(view.providers[0].primary.is_none());
    clock.set(60);
    c.tick();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    release_tx.send(()).unwrap();
    let view = changed(&rx, |v| v.providers[0].primary.is_some());
    assert_eq!(view.providers[0].primary.as_ref().unwrap().used, 0.8);
    c.shutdown();
}

#[test]
fn stale_completion_is_discarded_and_replacement_retried() {
    for stale_failure in [false, true] {
        let clock = Arc::new(FakeClock::default());
        let history = Arc::new(UsageHistory::new());
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        let old = source(move |cancel| {
            ready_signal(&started_tx, cancel, &release_rx.lock().unwrap());
            if stale_failure {
                Err(FetchError::Failed("stale failure".into()))
            } else {
                Ok(snapshot(0.9))
            }
        });
        let new = source(|_| Ok(snapshot(0.2)));
        let mut c = Coordinator::new(
            vec![entry("provider")],
            vec![("provider".into(), old)],
            history,
            clock,
        )
        .unwrap();
        let rx = c.subscribe();
        c.start().unwrap();
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        c.set_source("PROVIDER", Some(new)).unwrap();
        let cleared = changed(&rx, |v| v.providers[0].revision() == 1);
        assert!(cleared.providers[0].primary.is_none());
        release_tx.send(()).unwrap();
        let updated = match wait_event(&rx, |e| {
            if let Event::StateChanged(v) = e {
                assert_ne!(v.providers[0].error.as_deref(), Some("stale failure"));
                assert_ne!(v.providers[0].primary.as_ref().map(|w| w.used), Some(0.9));
                v.providers[0].primary.is_some()
            } else {
                false
            }
        }) {
            Event::StateChanged(v) => v,
            _ => unreachable!(),
        };
        assert_eq!(updated.providers[0].primary.as_ref().unwrap().used, 0.2);
        c.shutdown();
    }
}

#[test]
fn sample_warmup_captured_time_refresh_failure_and_disconnect() {
    let clock = Arc::new(FakeClock::default());
    let history = Arc::new(UsageHistory::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let s = source(move |_| match counter.fetch_add(1, Ordering::SeqCst) {
        0 => {
            let mut result = snapshot(1.5);
            result.captured_at = Some(Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap());
            Ok(result)
        }
        1 => Err(FetchError::Failed("offline".into())),
        _ => Err(FetchError::NotConnected("signed out".into())),
    });
    let mut c = Coordinator::new(
        vec![entry("example")],
        vec![("example".into(), s)],
        history.clone(),
        clock.clone(),
    )
    .unwrap();
    let rx = c.subscribe();
    c.tick();
    changed(&rx, |v| v.providers[0].primary.is_some());
    assert_eq!(history.total_samples(), 0);
    clock.set(5);
    c.tick();
    assert!(matches!(
        wait_event(&rx, |e| matches!(e, Event::Sampled(_))),
        Event::Sampled(_)
    ));
    let points = history.points("scope", UsageWindow::Primary);
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].used, 1.0);
    assert_eq!(
        points[0].at,
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
            .unwrap()
            .fixed_offset()
    );
    clock.set(60);
    c.tick();
    let v = changed(&rx, |v| v.providers[0].error.is_some());
    assert_eq!(v.providers[0].primary.as_ref().unwrap().used, 1.0);
    clock.set(605);
    c.tick();
    let v = changed(&rx, |v| !v.providers[0].linked);
    assert_eq!(v.providers[0].note, "signed out");
    assert!(v.providers[0].primary.is_none());
    assert_eq!(history.total_samples(), 1); // error was present when sampling ran
    assert_eq!(
        v.last_sample_at,
        Some(Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 5).unwrap())
    );
    c.shutdown();
}

#[test]
fn warmup_stops_after_24_retries_and_does_not_backfill() {
    let clock = Arc::new(FakeClock::default());
    let history = Arc::new(UsageHistory::new());
    let mut c = Coordinator::new(vec![entry("x")], vec![], history.clone(), clock.clone()).unwrap();
    let rx = c.subscribe();
    c.tick();
    for i in 1..=24 {
        clock.set(i * 5);
        c.tick();
    }
    let s = source(|_| {
        let mut result = snapshot(0.4);
        // Refreshes racing the next tick must not change the observation time.
        result.captured_at = Some(Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap());
        Ok(result)
    });
    c.set_source("x", Some(s)).unwrap();
    clock.set(121);
    c.tick();
    changed(&rx, |v| v.providers[0].primary.is_some());
    clock.set(719);
    c.tick();
    assert_eq!(history.total_samples(), 0);
    clock.set(720);
    c.tick();
    assert_eq!(history.total_samples(), 1);
    assert!(matches!(
        wait_event(&rx, |e| matches!(e, Event::Sampled(_))),
        Event::Sampled(_)
    ));
    clock.set(10_000);
    c.tick(); // one attempted sample, no synthetic observations for missed intervals
    assert_eq!(history.total_samples(), 1);
    let sampled = rx
        .try_iter()
        .filter(|e| matches!(e, Event::Sampled(_)))
        .count();
    assert_eq!(sampled, 1);
    c.shutdown();
}

#[test]
fn scheduler_wakes_on_fake_time_and_shutdown_cancels_and_joins() {
    let clock = Arc::new(FakeClock::default());
    let (started_tx, started_rx) = mpsc::channel();
    let (exited_tx, exited_rx) = mpsc::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let s = source(move |cancel| {
        let n = count.fetch_add(1, Ordering::SeqCst);
        started_tx.send(n).unwrap();
        if n == 0 {
            return Ok(snapshot(0.1));
        }
        while !cancel.is_cancelled() {
            std::thread::sleep(Duration::from_millis(2));
        }
        exited_tx.send(()).unwrap();
        Ok(snapshot(0.9))
    });
    let mut c = Coordinator::new(
        vec![entry("x")],
        vec![("x".into(), s)],
        Arc::new(UsageHistory::new()),
        clock.clone(),
    )
    .unwrap();
    let rx = c.subscribe();
    c.start().unwrap();
    assert_eq!(started_rx.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
    changed(&rx, |v| v.providers[0].primary.is_some());
    clock.set(60);
    c.wake();
    assert_eq!(started_rx.recv_timeout(Duration::from_secs(3)).unwrap(), 1);
    c.shutdown();
    exited_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(c.state().providers[0].primary.as_ref().unwrap().used, 0.1);
    assert!(c.start().is_err());
    c.tick();
    c.shutdown();
}

#[test]
fn refresh_requests_coalesce_and_clear_invalidates() {
    let clock = Arc::new(FakeClock::default());
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let s = source(move |cancel| {
        let n = count.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            ready_signal(&started_tx, cancel, &release_rx.lock().unwrap());
        }
        Ok(snapshot(if n == 0 { 0.9 } else { 0.3 }))
    });
    let mut c = Coordinator::new(
        vec![entry("x")],
        vec![("x".into(), s)],
        Arc::new(UsageHistory::new()),
        clock,
    )
    .unwrap();
    let rx = c.subscribe();
    c.start().unwrap();
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    c.request_refresh().unwrap();
    c.request_refresh().unwrap();
    c.clear_values("x").unwrap();
    let cleared = changed(&rx, |v| v.providers[0].revision() == 1);
    assert!(cleared.providers[0].primary.is_none());
    release_tx.send(()).unwrap();
    let v = changed(&rx, |v| v.providers[0].primary.is_some());
    assert_eq!(v.providers[0].primary.as_ref().unwrap().used, 0.3);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    c.shutdown();
}

#[test]
fn panic_in_one_provider_does_not_prevent_another() {
    let clock = Arc::new(FakeClock::default());
    let bad = source(|_| panic!("synthetic panic"));
    let good = source(|_| Ok(snapshot(0.6)));
    let mut c = Coordinator::new(
        vec![entry("bad"), entry("good")],
        vec![("bad".into(), bad), ("good".into(), good)],
        Arc::new(UsageHistory::new()),
        clock,
    )
    .unwrap();
    let rx = c.subscribe();
    c.tick();
    let v = changed(&rx, |v| {
        v.providers[0].error.is_some() && v.providers[1].primary.is_some()
    });
    assert_eq!(v.providers[0].error.as_deref(), Some("provider panicked"));
    assert_eq!(v.providers[1].primary.as_ref().unwrap().used, 0.6);
    c.shutdown();
}

#[test]
fn catalog_validation_and_unlinked_state() {
    let clock = Arc::new(FakeClock::default());
    let h = Arc::new(UsageHistory::new());
    let mut disabled = entry("disabled");
    disabled.enabled = false;
    let c = Coordinator::new(vec![entry("x"), disabled], vec![], h.clone(), clock.clone()).unwrap();
    assert_eq!(c.state().providers.len(), 1);
    assert!(!c.state().providers[0].linked);
    assert!(Coordinator::new(
        vec![entry("x"), entry("X")],
        vec![],
        h.clone(),
        clock.clone()
    )
    .is_err());
    assert!(Coordinator::new(
        vec![entry("x")],
        vec![("missing".into(), source(|_| Ok(snapshot(0.0))))],
        h.clone(),
        clock.clone()
    )
    .is_err());
    assert!(Coordinator::new(
        vec![entry("x")],
        vec![
            ("x".into(), source(|_| Ok(snapshot(0.0)))),
            ("X".into(), source(|_| Ok(snapshot(0.0))))
        ],
        h,
        clock
    )
    .is_err());
}

#[test]
fn bounded_slow_listener_drops_new_events_but_legacy_stream_remains_lossless() {
    let mut c = Coordinator::new(
        vec![entry("x")],
        vec![],
        Arc::new(UsageHistory::new()),
        Arc::new(FakeClock::default()),
    )
    .unwrap();
    let bounded = c.subscribe_bounded(2);
    let legacy = c.subscribe();
    let dropped_bounded = c.subscribe_bounded(1);
    let dropped_legacy = c.subscribe();
    drop(dropped_bounded);
    drop(dropped_legacy);
    for _ in 0..200 {
        c.clear_values("x").unwrap();
    }
    for revision in 1..=200 {
        match legacy.try_recv().unwrap() {
            Event::StateChanged(v) => assert_eq!(v.providers[0].revision(), revision),
            _ => panic!("unexpected sample"),
        }
    }
    for revision in 1..=2 {
        match bounded.try_recv().unwrap() {
            Event::StateChanged(v) => assert_eq!(v.providers[0].revision(), revision),
            _ => panic!("unexpected sample"),
        }
    }
    assert!(matches!(bounded.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert_eq!(c.state().providers[0].revision(), 200);
    c.clear_values("x").unwrap();
    match bounded.try_recv().unwrap() {
        Event::StateChanged(v) => assert_eq!(v.providers[0].revision(), 201),
        _ => panic!("unexpected sample"),
    }
    c.shutdown();
    assert!(matches!(
        bounded.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert!(matches!(
        c.subscribe().try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert!(matches!(
        c.subscribe_bounded(1).try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn full_bounded_queue_may_drop_samples_without_blocking_others() {
    let clock = Arc::new(FakeClock::default());
    let history = Arc::new(UsageHistory::new());
    let mut c = Coordinator::new(
        vec![entry("x")],
        vec![("x".into(), source(|_| Ok(snapshot(0.4))))],
        history.clone(),
        clock.clone(),
    )
    .unwrap();
    let bounded = c.subscribe_bounded(1);
    let legacy = c.subscribe();
    c.clear_values("x").unwrap(); // occupies the bounded queue
    c.tick();
    changed(&legacy, |v| v.providers[0].primary.is_some());
    clock.set(5);
    c.tick();
    wait_event(&legacy, |e| matches!(e, Event::Sampled(_)));
    assert_eq!(history.total_samples(), 1);
    assert!(matches!(bounded.try_recv(), Ok(Event::StateChanged(_))));
    assert!(matches!(bounded.try_recv(), Err(mpsc::TryRecvError::Empty)));
    c.shutdown();
}

#[test]
#[should_panic(expected = "subscriber capacity must be positive")]
fn bounded_subscription_rejects_zero_capacity() {
    let c = Coordinator::new(
        vec![],
        vec![],
        Arc::new(UsageHistory::new()),
        Arc::new(FakeClock::default()),
    )
    .unwrap();
    let _ = c.subscribe_bounded(0);
}

#[test]
fn removal_and_multiple_replacements_wait_for_old_fetch_and_discard_disconnect() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    let old = source(move |_| {
        started_tx.send(()).unwrap();
        let _ = release_rx.lock().unwrap().recv();
        Err(FetchError::NotConnected("obsolete disconnect".into()))
    });
    let obsolete_calls = Arc::new(AtomicUsize::new(0));
    let count = obsolete_calls.clone();
    let obsolete = source(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(snapshot(0.8))
    });
    let latest_calls = Arc::new(AtomicUsize::new(0));
    let count = latest_calls.clone();
    let latest = source(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(snapshot(0.2))
    });
    let mut c = Coordinator::new(
        vec![entry("x")],
        vec![("x".into(), old)],
        Arc::new(UsageHistory::new()),
        Arc::new(FakeClock::default()),
    )
    .unwrap();
    let rx = c.subscribe();
    c.start().unwrap();
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    c.set_source("x", None).unwrap();
    assert!(!c.state().providers[0].linked);
    c.set_source("x", Some(obsolete)).unwrap();
    c.request_refresh().unwrap();
    c.set_source("x", Some(latest)).unwrap();
    c.clear_values("x").unwrap();
    c.tick();
    assert_eq!(obsolete_calls.load(Ordering::SeqCst), 0);
    assert_eq!(latest_calls.load(Ordering::SeqCst), 0);
    release_tx.send(()).unwrap();
    let view = changed(&rx, |v| {
        assert_ne!(v.providers[0].note, "obsolete disconnect");
        v.providers[0].primary.is_some()
    });
    assert_eq!(view.providers[0].primary.as_ref().unwrap().used, 0.2);
    assert!(view.providers[0].linked);
    assert_eq!(view.providers[0].revision(), 4);
    assert_eq!(obsolete_calls.load(Ordering::SeqCst), 0);
    assert_eq!(latest_calls.load(Ordering::SeqCst), 1);
    c.shutdown();
}

#[test]
fn shutdown_joins_even_a_cancelled_worker_until_it_really_returns() {
    let (started_tx, started_rx) = mpsc::channel();
    let (cancelled_tx, cancelled_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    let s = source(move |cancel| {
        started_tx.send(()).unwrap();
        while !cancel.is_cancelled() {
            std::thread::yield_now();
        }
        cancelled_tx.send(()).unwrap();
        let _ = release_rx.lock().unwrap().recv();
        Ok(snapshot(0.7))
    });
    let mut c = Coordinator::new(
        vec![entry("x")],
        vec![("x".into(), s)],
        Arc::new(UsageHistory::new()),
        Arc::new(FakeClock::default()),
    )
    .unwrap();
    let rx = c.subscribe();
    c.tick();
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let (done_tx, done_rx) = mpsc::channel();
    let joiner = std::thread::spawn(move || {
        c.shutdown();
        done_tx.send(c).unwrap();
    });
    cancelled_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    release_tx.send(()).unwrap();
    let c = done_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    joiner.join().unwrap();
    assert!(c.state().providers[0].primary.is_none());
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    drop(c);
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

struct DropSignal(mpsc::Sender<()>);
impl Drop for DropSignal {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

#[test]
fn detached_shutdown_does_not_join_or_retain_coordinator_for_stuck_fetch() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (released_tx, released_rx) = mpsc::channel();
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    let marker = DropSignal(dropped_tx);
    let s = source(move |cancel| {
        let _keep = &marker;
        started_tx.send(()).unwrap();
        let _ = release_rx.lock().unwrap().recv(); // deliberately ignores cancellation
        released_tx.send(cancel.is_cancelled()).unwrap();
        Ok(snapshot(0.9))
    });
    let history = Arc::new(UsageHistory::new());
    let weak_history = Arc::downgrade(&history);
    let mut c = Coordinator::new(
        vec![entry("x")],
        vec![("x".into(), s)],
        history,
        Arc::new(FakeClock::default()),
    )
    .unwrap();
    let rx = c.subscribe();
    c.tick();
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let (done_tx, done_rx) = mpsc::channel();
    let stopper = std::thread::spawn(move || {
        c.shutdown_detached();
        c.shutdown_detached();
        c.shutdown(); // detached work is no longer joinable
        assert!(c.request_refresh().is_err());
        c.tick();
        drop(c);
        done_tx.send(()).unwrap();
    });
    done_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("detached shutdown waited for stuck fetch");
    stopper.join().unwrap();
    assert!(weak_history.upgrade().is_none());
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert!(matches!(
        dropped_rx.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    release_tx.send(()).unwrap();
    assert!(released_rx.recv_timeout(Duration::from_secs(3)).unwrap());
    dropped_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn detached_scheduler_discards_late_completion_and_preserves_queued_events() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    let marker = DropSignal(dropped_tx);
    let s = source(move |_| {
        let _keep = &marker;
        started_tx.send(()).unwrap();
        let _ = release_rx.lock().unwrap().recv();
        Ok(snapshot(0.9))
    });
    let mut c = Coordinator::new(
        vec![entry("x")],
        vec![("x".into(), s)],
        Arc::new(UsageHistory::new()),
        Arc::new(FakeClock::default()),
    )
    .unwrap();
    let legacy = c.subscribe();
    let bounded = c.subscribe_bounded(1);
    c.start().unwrap();
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    c.set_source("x", None).unwrap();
    c.shutdown_detached();
    assert!(matches!(legacy.try_recv(), Ok(Event::StateChanged(_))));
    assert!(matches!(bounded.try_recv(), Ok(Event::StateChanged(_))));
    assert!(matches!(
        bounded.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    release_tx.send(()).unwrap();
    dropped_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(matches!(legacy.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(c.state().providers[0].primary.is_none());
    assert!(!c.state().providers[0].linked);
    assert!(c.state().last_refresh_at.is_none());
    assert!(c
        .set_source("x", Some(source(|_| Ok(snapshot(0.3)))))
        .is_err());
    assert!(c.start().is_err());
}

#[test]
fn no_sampling_repeated_fetches_update_state_without_sample_events() {
    let clock = Arc::new(FakeClock::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let s = source(move |_| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        let mut value = snapshot(0.4);
        // Deliberately mix absent, reused and unique, unverified keys.
        value.history_key = match n % 3 {
            0 => None,
            1 => Some("same-untrusted-key".into()),
            _ => Some(format!("unique-{n}")),
        };
        value.note = Some(format!("synthetic-{n}"));
        Ok(value)
    });
    let mut c =
        Coordinator::new_without_sampling(vec![entry("x")], vec![("x".into(), s)], clock.clone())
            .unwrap();
    let rx = c.subscribe();
    for n in 0..65_537 {
        clock.set(n * 600);
        if n != 0 {
            c.request_refresh().unwrap();
        }
        c.tick();
        let view = match wait_event(&rx, |event| match event {
            Event::StateChanged(v) => v.providers[0].note == format!("synthetic-{n}"),
            Event::Sampled(_) => panic!("sampling was disabled"),
        }) {
            Event::StateChanged(view) => view,
            Event::Sampled(_) => unreachable!(),
        };
        assert_eq!(view.providers[0].primary.as_ref().unwrap().used, 0.4);
        assert!(view.last_refresh_at.is_some());
        assert!(view.last_sample_at.is_none());
        assert!(rx
            .try_iter()
            .all(|event| !matches!(event, Event::Sampled(_))));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 65_537);
    c.shutdown();
    assert!(c.state().last_sample_at.is_none());
    assert!(rx
        .try_iter()
        .all(|event| !matches!(event, Event::Sampled(_))));
}

#[test]
fn no_sampling_concurrent_replacements_discard_late_aba_fetch() {
    for stale_error in [false, true] {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let a = source(move |_| {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                started_tx.send(()).unwrap();
                let _ = release_rx.lock().unwrap().recv();
                if stale_error {
                    return Err(FetchError::Failed("obsolete".into()));
                }
                return Ok(snapshot(0.9));
            }
            Ok(snapshot(0.2))
        });
        let b = source(|_| Ok(snapshot(0.7)));
        let mut c = Coordinator::new_without_sampling(
            vec![entry("x")],
            vec![("x".into(), a.clone())],
            Arc::new(FakeClock::default()),
        )
        .unwrap();
        let rx = c.subscribe();
        c.start().unwrap();
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let c = &c;
                let b = b.clone();
                scope.spawn(move || {
                    for _ in 0..40 {
                        c.set_source("x", Some(b.clone())).unwrap();
                        c.clear_values("x").unwrap();
                        c.request_refresh().unwrap();
                        c.tick();
                        assert!(c.state().last_sample_at.is_none());
                    }
                });
            }
        });
        // A -> B -> A: same Arc must not make the original completion current.
        c.set_source("x", Some(a)).unwrap();
        release_tx.send(()).unwrap();
        let result = wait_event(&rx, |event| match event {
            Event::StateChanged(view) => {
                assert_ne!(
                    view.providers[0].primary.as_ref().map(|p| p.used),
                    Some(0.9)
                );
                assert_ne!(view.providers[0].error.as_deref(), Some("obsolete"));
                assert!(view.last_sample_at.is_none());
                view.providers[0]
                    .primary
                    .as_ref()
                    .is_some_and(|p| p.used == 0.2)
            }
            Event::Sampled(_) => panic!("sampling was disabled"),
        });
        assert!(matches!(result, Event::StateChanged(_)));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        c.shutdown();
        assert!(rx
            .try_iter()
            .all(|event| !matches!(event, Event::Sampled(_))));
        assert!(c.request_refresh().is_err());
    }
}

#[test]
fn no_sampling_source_transitions_reset_old_snapshot_labels() {
    for transition in 0..3 {
        let mut catalog = entry("x");
        catalog.primary_label = "catalog-primary".into();
        catalog.secondary_label = "catalog-secondary".into();
        let initial = source(|_| {
            let mut value = snapshot(0.4);
            value.history_key = None; // As in the production source wrapper.
            value.primary_label = Some("old-primary".into());
            value.secondary_label = Some("old-secondary".into());
            Ok(value)
        });
        let replacement = source(|_| {
            let mut value = snapshot(0.7);
            value.history_key = None;
            Ok(value) // New source does not supply window labels.
        });
        let mut c = Coordinator::new_without_sampling(
            vec![catalog],
            vec![("x".into(), initial)],
            Arc::new(FakeClock::default()),
        )
        .unwrap();
        let events = c.subscribe();
        c.tick();
        let old = changed(&events, |v| v.providers[0].primary.is_some());
        assert_eq!(old.providers[0].primary_label, "old-primary");
        assert_eq!(old.providers[0].secondary_label, "old-secondary");

        match transition {
            0 => c.clear_values("x").unwrap(),
            1 => c.set_source("x", Some(replacement)).unwrap(),
            _ => c.set_source("x", None).unwrap(),
        }
        let cleared = changed(&events, |v| v.providers[0].revision() == 1);
        assert_eq!(cleared.providers[0].primary_label, "catalog-primary");
        assert_eq!(cleared.providers[0].secondary_label, "catalog-secondary");
        assert!(cleared.providers[0].history_key.is_none());
        assert!(cleared.last_sample_at.is_none());
        if transition == 1 {
            c.tick();
            let new = changed(&events, |v| v.providers[0].primary.is_some());
            assert_eq!(new.providers[0].primary_label, "catalog-primary");
            assert_eq!(new.providers[0].secondary_label, "catalog-secondary");
            assert!(new.last_sample_at.is_none());
        }
        c.shutdown();
    }
}

#[test]
fn no_sampling_clear_and_source_changes_remove_previous_snapshot_key() {
    // Exercise clear, replacement, and removal separately, with no scheduler
    // racing the assertions. Keys are deliberately synthetic and untrusted.
    for transition in 0..3 {
        let initial = source(|_| {
            let mut value = snapshot(0.4);
            value.history_key = Some("old-synthetic-key".into());
            Ok(value)
        });
        let replacement = source(|_| {
            let mut value = snapshot(0.7);
            value.history_key = Some("new-synthetic-key".into());
            Ok(value)
        });
        let mut c = Coordinator::new_without_sampling(
            vec![entry("x")],
            vec![("x".into(), initial)],
            Arc::new(FakeClock::default()),
        )
        .unwrap();
        let events = c.subscribe();
        let bounded = c.subscribe_bounded(1);
        c.tick();
        let previous = changed(&events, |v| v.providers[0].primary.is_some());
        assert_eq!(
            previous.providers[0].history_key.as_deref(),
            Some("old-synthetic-key")
        );

        match transition {
            0 => c.clear_values("x").unwrap(),
            1 => c.set_source("x", Some(replacement)).unwrap(),
            _ => c.set_source("x", None).unwrap(),
        }
        let cleared = changed(&events, |v| v.providers[0].revision() == 1);
        assert!(cleared.providers[0].history_key.is_none());
        assert!(cleared.providers[0].primary.is_none());
        assert!(cleared.last_sample_at.is_none());
        assert!(c.state().providers[0].history_key.is_none());
        // Already-returned or queued snapshots cannot be revoked. A full
        // bounded queue drops the transition event, so state() is authoritative.
        assert_eq!(
            previous.providers[0].history_key.as_deref(),
            Some("old-synthetic-key")
        );
        match bounded.try_recv().unwrap() {
            Event::StateChanged(v) => assert_eq!(
                v.providers[0].history_key.as_deref(),
                Some("old-synthetic-key")
            ),
            Event::Sampled(_) => panic!("sampling was disabled"),
        }
        assert!(matches!(bounded.try_recv(), Err(mpsc::TryRecvError::Empty)));

        if transition == 1 {
            c.tick();
            let next = changed(&events, |v| v.providers[0].primary.is_some());
            assert_eq!(
                next.providers[0].history_key.as_deref(),
                Some("new-synthetic-key")
            );
            assert!(next.last_sample_at.is_none());
        }
        assert!(events
            .try_iter()
            .all(|event| !matches!(event, Event::Sampled(_))));
        c.shutdown();
    }
}

#[test]
fn no_sampling_replacement_never_republishes_a_late_snapshot_key() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let old = source(move |_| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        if n == 1 {
            started_tx.send(()).unwrap();
            // Bound teardown even if an assertion fails before release.
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3));
        }
        let mut value = snapshot(0.4);
        value.history_key = Some(if n == 0 { "old" } else { "late-old" }.into());
        Ok(value)
    });
    let new = source(|_| {
        let mut value = snapshot(0.7);
        value.history_key = Some("replacement".into());
        Ok(value)
    });
    let mut c = Coordinator::new_without_sampling(
        vec![entry("x")],
        vec![("x".into(), old)],
        Arc::new(FakeClock::default()),
    )
    .unwrap();
    let events = c.subscribe();
    c.start().unwrap();
    let first = changed(&events, |v| v.providers[0].primary.is_some());
    assert_eq!(first.providers[0].history_key.as_deref(), Some("old"));
    c.request_refresh().unwrap();
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    c.set_source("x", Some(new)).unwrap();
    let cleared = changed(&events, |v| v.providers[0].revision() == 1);
    assert!(cleared.providers[0].history_key.is_none());
    release_tx.send(()).unwrap();
    let next = match wait_event(&events, |event| match event {
        Event::StateChanged(v) => {
            assert_ne!(v.providers[0].history_key.as_deref(), Some("late-old"));
            assert!(v.last_sample_at.is_none());
            v.providers[0].primary.is_some()
        }
        Event::Sampled(_) => panic!("sampling was disabled"),
    }) {
        Event::StateChanged(view) => view,
        Event::Sampled(_) => unreachable!(),
    };
    assert_eq!(
        next.providers[0].history_key.as_deref(),
        Some("replacement")
    );
    c.shutdown();
}

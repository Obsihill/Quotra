use chrono::{Duration, TimeZone, Utc};
use quotra_core::{bounded_history::RecordResult, UsageWindow};
use quotra_providers::{ProviderSnapshot, WindowUsage};
use quotra_runtime::isolated_history::{CompletionError, IsolatedHistory};
use std::sync::{mpsc, Arc, Mutex};

fn time(seconds: i64) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() + Duration::seconds(seconds)
}
fn snapshot(
    primary: Option<f64>,
    secondary: Option<f64>,
    captured: Option<i64>,
) -> ProviderSnapshot {
    let window = |used| WindowUsage {
        used,
        resets_at: None,
    };
    ProviderSnapshot {
        primary: primary.map(window),
        secondary: secondary.map(window),
        captured_at: captured.map(time),
        // Deliberately identical even across accounts: never used as identity.
        history_key: Some("untrusted-shared-key".into()),
        ..Default::default()
    }
}
fn stored(result: &Option<RecordResult>) -> bool {
    matches!(result, Some(RecordResult::Stored { .. }))
}

#[test]
fn same_untrusted_identity_never_joins_observations_or_windows() {
    let mut h = IsolatedHistory::new(8, Duration::days(7)).unwrap();
    let t = h.begin().unwrap();
    let a = h
        .complete(t, &snapshot(Some(0.1), Some(0.9), Some(1)), time(1))
        .unwrap();
    let t = h.begin().unwrap();
    let b = h
        .complete(t, &snapshot(Some(0.7), Some(0.2), Some(2)), time(2))
        .unwrap();
    assert!(
        stored(&a.primary) && stored(&a.secondary) && stored(&b.primary) && stored(&b.secondary)
    );
    assert_eq!(h.series_count(), 4);
    assert_eq!(h.total_samples(), 4);
    assert_eq!(h.points(&a.observation, UsageWindow::Primary)[0].used, 0.1);
    assert_eq!(
        h.points(&a.observation, UsageWindow::Secondary)[0].used,
        0.9
    );
    assert_eq!(h.points(&b.observation, UsageWindow::Primary)[0].used, 0.7);
    assert_eq!(
        h.points(&b.observation, UsageWindow::Secondary)[0].used,
        0.2
    );
    assert_eq!(h.points(&a.observation, UsageWindow::Primary).len(), 1);
}

#[test]
fn supersession_and_lifecycle_changes_discard_pending_completions() {
    let mut h = IsolatedHistory::new(4, Duration::seconds(10)).unwrap();
    let first = h.begin().unwrap();
    let second = h.begin().unwrap();
    assert!(matches!(
        h.complete(first, &snapshot(Some(0.1), None, None), time(0)),
        Err(CompletionError::StaleOrForeignTicket)
    ));
    h.invalidate(); // account/reset/source changes, including A -> B -> A
    assert!(matches!(
        h.complete(second, &snapshot(Some(0.2), None, None), time(0)),
        Err(CompletionError::StaleOrForeignTicket)
    ));
    let live = h.begin().unwrap();
    let retained = h
        .complete(live, &snapshot(Some(0.3), None, None), time(0))
        .unwrap()
        .observation;
    let pending = h.begin().unwrap();
    assert_eq!(h.remove(&retained), 1);
    assert!(matches!(
        h.complete(pending, &snapshot(Some(0.8), None, None), time(1)),
        Err(CompletionError::StaleOrForeignTicket)
    ));
    let pending = h.begin().unwrap();
    h.prune(time(30));
    assert!(matches!(
        h.complete(pending, &snapshot(Some(0.8), None, None), time(30)),
        Err(CompletionError::StaleOrForeignTicket)
    ));
    assert_eq!(h.total_samples(), 0);
}

#[test]
fn foreign_tickets_and_handles_cannot_access_another_store() {
    let mut a = IsolatedHistory::new(2, Duration::days(1)).unwrap();
    let mut b = IsolatedHistory::new(2, Duration::days(1)).unwrap();
    let ta = a.begin().unwrap();
    let tb = b.begin().unwrap(); // same internal sequence, different instance
    assert!(matches!(
        b.complete(ta, &snapshot(Some(0.9), None, None), time(0)),
        Err(CompletionError::StaleOrForeignTicket)
    ));
    let ob = b
        .complete(tb, &snapshot(Some(0.2), None, None), time(0))
        .unwrap()
        .observation;
    let ta = a.begin().unwrap();
    let oa = a
        .complete(ta, &snapshot(Some(0.7), None, None), time(0))
        .unwrap()
        .observation;
    assert!(a.points(&ob, UsageWindow::Primary).is_empty());
    assert!(b.points(&oa, UsageWindow::Primary).is_empty());
    assert_eq!(a.remove(&ob), 0);
    assert_eq!(a.total_samples(), 1);
}

#[test]
fn timestamps_nonfinite_clamping_and_prune_are_explicit() {
    let mut h = IsolatedHistory::new(5, Duration::seconds(10)).unwrap();
    let t = h.begin().unwrap();
    assert!(matches!(
        h.complete(t, &snapshot(Some(0.5), None, Some(2)), time(1)),
        Err(CompletionError::FutureCapture)
    ));
    let t = h.begin().unwrap();
    let bad = h
        .complete(t, &snapshot(Some(f64::NAN), Some(2.0), Some(0)), time(0))
        .unwrap();
    assert_eq!(bad.primary, Some(RecordResult::NonFinite));
    assert!(stored(&bad.secondary));
    assert_eq!(
        h.points(&bad.observation, UsageWindow::Secondary)[0].used,
        1.0
    );
    let t = h.begin().unwrap();
    let old = h
        .complete(t, &snapshot(Some(-2.0), None, None), time(-1))
        .unwrap();
    assert_eq!(
        h.points(&old.observation, UsageWindow::Primary)[0].used,
        0.0
    );
    // Backward clock does not erase samples; explicit forward prune does.
    assert_eq!(h.total_samples(), 2);
    assert_eq!(h.prune(time(9)).removed_samples, 0); // boundary included
    assert_eq!(h.prune(time(11)).removed_samples, 2);
    assert!(h.points(&old.observation, UsageWindow::Primary).is_empty());
    assert!(h
        .points(&bad.observation, UsageWindow::Secondary)
        .is_empty());
}

#[test]
fn capacity_eviction_and_reentry_do_not_resurrect_old_handles() {
    let mut h = IsolatedHistory::new(1, Duration::days(1)).unwrap();
    let t = h.begin().unwrap();
    let a = h
        .complete(t, &snapshot(Some(0.1), None, Some(1)), time(1))
        .unwrap();
    let t = h.begin().unwrap();
    let b = h
        .complete(t, &snapshot(Some(0.9), None, Some(2)), time(2))
        .unwrap();
    assert!(matches!(
        b.primary,
        Some(RecordResult::Stored {
            evicted: Some(_),
            ..
        })
    ));
    assert!(h.points(&a.observation, UsageWindow::Primary).is_empty());
    assert_eq!(h.points(&b.observation, UsageWindow::Primary)[0].used, 0.9);
    let t = h.begin().unwrap();
    let older = h
        .complete(t, &snapshot(Some(0.3), None, Some(0)), time(2))
        .unwrap();
    assert_eq!(older.primary, Some(RecordResult::BelowCapacityCutoff));
    assert!(h
        .points(&older.observation, UsageWindow::Primary)
        .is_empty());
    assert_eq!(h.remove(&b.observation), 1);
    let t = h.begin().unwrap();
    let c = h
        .complete(t, &snapshot(Some(0.4), None, Some(0)), time(2))
        .unwrap();
    assert!(stored(&c.primary));
    assert!(h.points(&a.observation, UsageWindow::Primary).is_empty());
    assert!(h.points(&b.observation, UsageWindow::Primary).is_empty());
}

#[test]
fn equal_instant_capacity_ties_can_evict_the_first_window() {
    assert!(IsolatedHistory::new(0, Duration::days(1)).is_err());
    assert!(IsolatedHistory::new(1, Duration::seconds(-1)).is_err());
    let mut h = IsolatedHistory::new(1, Duration::days(1)).unwrap();
    let ticket = h.begin().unwrap();
    let completion = h
        .complete(ticket, &snapshot(Some(0.1), Some(0.9), Some(0)), time(0))
        .unwrap();
    assert!(stored(&completion.primary));
    assert!(matches!(
        completion.secondary,
        Some(RecordResult::Stored {
            evicted: Some(_),
            ..
        })
    ));
    assert!(h
        .points(&completion.observation, UsageWindow::Primary)
        .is_empty());
    assert_eq!(
        h.points(&completion.observation, UsageWindow::Secondary)[0].used,
        0.9
    );
    assert_eq!(h.total_samples(), 1);
}

#[test]
fn shared_lifecycle_lock_rejects_a_blocked_old_completion() {
    let history = Arc::new(Mutex::new(
        IsolatedHistory::new(2, Duration::days(1)).unwrap(),
    ));
    let old = history.lock().unwrap().begin().unwrap();
    let (release, wait) = mpsc::channel();
    let worker_history = history.clone();
    let worker = std::thread::spawn(move || {
        wait.recv().unwrap();
        let mut h = worker_history.lock().unwrap();
        matches!(
            h.complete(old, &snapshot(Some(0.9), None, None), time(0)),
            Err(CompletionError::StaleOrForeignTicket)
        )
    });
    let fresh = {
        let mut h = history.lock().unwrap();
        h.invalidate();
        h.begin().unwrap()
    };
    release.send(()).unwrap();
    assert!(worker.join().unwrap());
    let mut h = history.lock().unwrap();
    let new = h
        .complete(fresh, &snapshot(Some(0.2), None, None), time(1))
        .unwrap();
    assert_eq!(
        h.points(&new.observation, UsageWindow::Primary)[0].used,
        0.2
    );
    assert_eq!(h.total_samples(), 1);
}

#[test]
fn long_synthetic_run_remains_bounded_beyond_widget_limit() {
    let mut h = IsolatedHistory::new(7, Duration::days(7)).unwrap();
    let mut first = None;
    for i in 0..80_000 {
        let ticket = h.begin().unwrap();
        let observation = h
            .complete(
                ticket,
                &snapshot(Some(i as f64), Some(0.4), Some(i)),
                time(i),
            )
            .unwrap()
            .observation;
        if first.is_none() {
            first = Some(observation);
        }
        assert!(h.series_count() <= 7);
        assert!(h.total_samples() <= 7);
    }
    assert_eq!(h.series_count(), 7);
    assert_eq!(h.total_samples(), 7);
    assert!(h
        .points(first.as_ref().unwrap(), UsageWindow::Primary)
        .is_empty());
}

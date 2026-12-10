use chrono::{Duration, FixedOffset, TimeZone, Utc};
use quotra_core::{
    bounded_history::{
        BoundedHistory, InvalidConfig, RecordResult, SeriesKey, MAX_KEY_COMPONENT_BYTES,
    },
    UsageWindow,
};
use std::sync::{Arc, Mutex};

fn key(provider: &str, account: &str, generation: &str, window: UsageWindow) -> SeriesKey {
    SeriesKey::new(provider, account, generation, window).unwrap()
}
fn at(seconds: i64) -> chrono::DateTime<FixedOffset> {
    Utc.timestamp_opt(seconds, 0)
        .single()
        .unwrap()
        .fixed_offset()
}
fn stored(evicted: Option<SeriesKey>, dropped_oldest: bool) -> RecordResult {
    RecordResult::Stored {
        evicted,
        dropped_oldest,
    }
}

#[test]
fn configuration_and_opaque_key_validation() {
    assert!(matches!(
        BoundedHistory::new(0, 1, Duration::zero()),
        Err(InvalidConfig::ZeroLimit)
    ));
    assert!(matches!(
        BoundedHistory::new(1, 0, Duration::zero()),
        Err(InvalidConfig::ZeroLimit)
    ));
    assert!(matches!(
        BoundedHistory::new(1, 1, Duration::seconds(-1)),
        Err(InvalidConfig::NegativeRetention)
    ));
    assert!(matches!(
        BoundedHistory::new(usize::MAX, 2, Duration::zero()),
        Err(InvalidConfig::SampleLimitOverflow)
    ));
    for bad in ["", " \t", &"x".repeat(MAX_KEY_COMPONENT_BYTES + 1)] {
        assert!(SeriesKey::new(bad, "a", "g", UsageWindow::Primary).is_err());
        assert!(SeriesKey::new("p", bad, "g", UsageWindow::Primary).is_err());
        assert!(SeriesKey::new("p", "a", bad, UsageWindow::Primary).is_err());
    }
    let allowed = "é".repeat(MAX_KEY_COMPONENT_BYTES / 2);
    let k = key(&allowed, "account", "gen", UsageWindow::Secondary);
    assert_eq!(k.provider(), allowed);
    assert_eq!(k.account(), "account");
    assert_eq!(k.generation(), "gen");
    assert_eq!(k.window(), UsageWindow::Secondary);
    assert!(!format!("{k:?}").contains("account"));
    // No delimiter concatenation, normalization, case folding, or silent aliasing.
    assert_ne!(
        key("a|b", "c", "d", UsageWindow::Primary),
        key("a", "b|c", "d", UsageWindow::Primary)
    );
    assert_ne!(
        key("p", "A", "g", UsageWindow::Primary),
        key("p", "a", "g", UsageWindow::Primary)
    );
}

#[test]
fn accounts_windows_and_generations_never_share_points() {
    let mut h = BoundedHistory::new(6, 3, Duration::days(7)).unwrap();
    let keys = [
        key("p", "a", "1", UsageWindow::Primary),
        key("p", "b", "1", UsageWindow::Primary),
        key("p", "a", "1", UsageWindow::Secondary),
        key("p", "a", "2", UsageWindow::Primary),
        key("q", "a", "1", UsageWindow::Primary),
    ];
    for (i, k) in keys.iter().enumerate() {
        assert!(h.points(k).is_empty());
        assert_eq!(
            h.record(k, (i as f64) / 10.0, at(i as i64)),
            stored(None, false)
        );
    }
    for (i, k) in keys.iter().enumerate() {
        assert_eq!(h.points(k).len(), 1);
        assert_eq!(h.points(k)[0].used, (i as f64) / 10.0);
    }
    // Removing one reset epoch has no effects on another identity or epoch.
    assert_eq!(h.remove(&keys[0]), 1);
    assert_eq!(h.remove(&keys[0]), 0);
    assert!(h.points(&keys[0]).is_empty());
    for k in &keys[1..] {
        assert_eq!(h.points(k).len(), 1);
    }
    assert_eq!(h.total_samples(), 4);
    assert_eq!(h.series_count(), 4);
    // The same key, if explicitly reused, starts empty, not with anyone else's points.
    assert_eq!(h.record(&keys[0], 0.9, at(10)), stored(None, false));
    assert_eq!(h.points(&keys[0])[0].used, 0.9);
}

#[test]
fn insertion_rejection_caps_clamping_and_wall_time_offsets() {
    let mut h = BoundedHistory::new(1, 2, Duration::seconds(10)).unwrap();
    let k = key("p", "a", "g", UsageWindow::Primary);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(h.record(&k, bad, at(10)), RecordResult::NonFinite);
    }
    assert_eq!(h.series_count(), 0);
    assert_eq!(h.record(&k, -0.5, at(10)), stored(None, false));
    let offset = FixedOffset::east_opt(9 * 3600).unwrap();
    assert_eq!(
        h.record(&k, 0.1, at(10).with_timezone(&offset)),
        RecordResult::NonIncreasing
    );
    assert_eq!(h.record(&k, 0.1, at(9)), RecordResult::NonIncreasing);
    assert_eq!(h.record(&k, 1.5, at(11)), stored(None, false));
    assert_eq!(
        h.points(&k).iter().map(|p| p.used).collect::<Vec<_>>(),
        vec![0.0, 1.0]
    );
    assert_eq!(h.record(&k, 0.4, at(12)), stored(None, true));
    assert_eq!(
        h.points(&k).iter().map(|p| p.at).collect::<Vec<_>>(),
        vec![at(11), at(12)]
    );
    assert_eq!(h.total_samples(), 2);
}

#[test]
fn deterministic_capacity_cutoff_ties_and_no_cross_association() {
    let mut h = BoundedHistory::new(2, 2, Duration::seconds(100)).unwrap();
    let a = key("p", "a", "g", UsageWindow::Primary);
    let b = key("p", "b", "g", UsageWindow::Primary);
    let c = key("p", "c", "g", UsageWindow::Primary);
    assert_eq!(h.record(&b, 0.2, at(10)), stored(None, false));
    assert_eq!(h.record(&c, 0.3, at(10)), stored(None, false));
    assert_eq!(h.record(&a, 0.1, at(10)), RecordResult::BelowCapacityCutoff);
    assert!(h.points(&a).is_empty());
    assert_eq!(h.record(&a, 0.1, at(9)), RecordResult::BelowCapacityCutoff);
    assert_eq!(h.record(&a, 0.1, at(11)), stored(Some(b.clone()), false));
    assert!(h.points(&b).is_empty());
    assert_eq!(h.points(&a)[0].used, 0.1);
    assert_eq!(h.points(&c)[0].used, 0.3);
    // Reintroduced b must not inherit evicted c's value.
    assert_eq!(h.record(&b, 0.8, at(12)), stored(Some(c.clone()), false));
    assert_eq!(h.points(&b)[0].used, 0.8);
    assert!(h.points(&c).is_empty());
}

#[test]
fn prune_boundary_clock_jumps_underflow_and_reset() {
    let mut h = BoundedHistory::new(4, 4, Duration::seconds(10)).unwrap();
    let a = key("p", "a", "epoch1", UsageWindow::Primary);
    let b = key("p", "b", "epoch1", UsageWindow::Primary);
    let a2 = key("p", "a", "epoch2", UsageWindow::Primary);
    h.record(&a, 0.1, at(9));
    h.record(&a, 0.2, at(10));
    h.record(&b, 0.3, at(9));
    let r = h.prune(at(20));
    assert_eq!(r.removed_samples, 2);
    assert_eq!(r.removed_series, vec![b.clone()]);
    assert_eq!(h.points(&a)[0].at, at(10)); // equality survives
    assert_eq!(h.total_samples(), 1);
    assert_eq!(h.series_count(), 1);
    // Wall clock rollback doesn't resurrect data and doesn't allow older samples.
    assert_eq!(h.prune(at(0)).removed_samples, 0);
    assert_eq!(h.record(&a, 0.4, at(9)), RecordResult::NonIncreasing);
    // A caller can explicitly create a new reset generation at an earlier clock.
    assert_eq!(h.record(&a2, 0.5, at(9)), stored(None, false));
    assert_eq!(h.points(&a2)[0].used, 0.5);
    assert_eq!(h.prune(at(1000)).removed_samples, 2); // forward jump is destructive
    assert_eq!(h.series_count(), 0);
    // With no tombstone, old keys can be resurrected; caller must prevent stale writes.
    assert_eq!(h.record(&a, 0.6, at(1)), stored(None, false));
    let min = chrono::DateTime::<Utc>::MIN_UTC.fixed_offset();
    assert_eq!(h.prune(min).removed_samples, 0);
    assert_eq!(h.remove(&a), 1);
}

#[test]
fn long_per_observation_run_is_bounded_and_never_reuses_another_series() {
    const CAP: usize = 64;
    const RUN: usize = 100_500; // exceeds the widget's 65,536 lifetime cap
    let mut h = BoundedHistory::new(CAP, 3, Duration::days(7)).unwrap();
    for i in 0..RUN {
        let k = key(
            "provider",
            "synthetic-account",
            &format!("observation-{i}"),
            UsageWindow::Primary,
        );
        assert!(h.points(&k).is_empty());
        let evicted = if i >= CAP {
            Some(key(
                "provider",
                "synthetic-account",
                &format!("observation-{}", i - CAP),
                UsageWindow::Primary,
            ))
        } else {
            None
        };
        let value = (i % 100) as f64 / 100.0;
        assert_eq!(
            h.record(&k, value, at(i as i64)),
            stored(evicted.clone(), false)
        );
        assert_eq!(h.points(&k).len(), 1);
        assert_eq!(h.points(&k)[0].used, value);
        if let Some(old) = evicted {
            assert!(h.points(&old).is_empty());
        }
        assert_eq!(h.series_count(), (i + 1).min(CAP));
        assert_eq!(h.total_samples(), (i + 1).min(CAP));
    }
    let r = h.prune(at(RUN as i64 + Duration::days(8).num_seconds()));
    assert_eq!(r.removed_samples, CAP);
    assert_eq!(r.removed_series.len(), CAP);
    assert_eq!(h.series_count(), 0);
    assert_eq!(h.total_samples(), 0);
}

#[test]
fn externally_locked_concurrent_distinct_accounts_remain_separate() {
    let h = Arc::new(Mutex::new(
        BoundedHistory::new(8, 100, Duration::days(1)).unwrap(),
    ));
    let mut handles = Vec::new();
    for i in 0..8 {
        let history = h.clone();
        handles.push(std::thread::spawn(move || {
            let k = key(
                "provider",
                &format!("account-{i}"),
                "epoch",
                UsageWindow::Primary,
            );
            for n in 0..100 {
                let mut locked = history.lock().unwrap();
                assert_eq!(
                    locked.record(&k, i as f64 / 10.0, at(n)),
                    stored(None, false)
                );
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let h = h.lock().unwrap();
    assert_eq!(h.total_samples(), 800);
    assert_eq!(h.series_count(), 8);
    for i in 0..8 {
        let k = key(
            "provider",
            &format!("account-{i}"),
            "epoch",
            UsageWindow::Primary,
        );
        let points = h.points(&k);
        assert_eq!(points.len(), 100);
        assert!(points.iter().all(|p| p.used == i as f64 / 10.0));
    }
}

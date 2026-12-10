use chrono::{Duration, TimeZone, Utc};
use quotra_core::{
    bounded_history::{BoundedHistory, RecordResult, SeriesKey},
    UsagePoint, UsageWindow,
};
use std::collections::BTreeMap;

// A deliberately simple, scan-based oracle with no recency index or running count.
#[test]
fn seeded_mixed_operations_match_scan_model() {
    let keys: Vec<_> = (0..24)
        .map(|i| {
            SeriesKey::new(
                if i % 2 == 0 { "one" } else { "two" },
                &format!("account-{}", i / 4),
                &format!("epoch-{}", i % 3),
                if i % 4 < 2 {
                    UsageWindow::Primary
                } else {
                    UsageWindow::Secondary
                },
            )
            .unwrap()
        })
        .collect();
    assert_eq!(
        keys.iter().collect::<std::collections::BTreeSet<_>>().len(),
        24
    );
    let mut actual = BoundedHistory::new(7, 5, Duration::seconds(20)).unwrap();
    let mut model: BTreeMap<SeriesKey, Vec<UsagePoint>> = BTreeMap::new();
    let mut seed: u64 = 0x4a39_b70d_9523_c481;
    for step in 0..50_000_i64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let k = &keys[(seed as usize) % keys.len()];
        let instant = Utc
            .timestamp_opt(step / 25 + ((seed >> 8) % 100) as i64 - 50, 0)
            .single()
            .unwrap()
            .fixed_offset();
        match (seed >> 16) % 10 {
            0 => {
                let expected = model.remove(k).map_or(0, |points| points.len());
                assert_eq!(actual.remove(k), expected, "step {step}");
            }
            1 => {
                let floor = instant - Duration::seconds(20);
                let mut removed = 0;
                let mut removed_keys = Vec::new();
                model.retain(|key, points| {
                    let before = points.len();
                    points.retain(|p| p.at >= floor);
                    removed += before - points.len();
                    if points.is_empty() {
                        removed_keys.push(key.clone());
                        false
                    } else {
                        true
                    }
                });
                let result = actual.prune(instant);
                assert_eq!(result.removed_samples, removed, "step {step}");
                assert_eq!(result.removed_series, removed_keys, "step {step}");
            }
            _ => {
                let value = ((seed >> 24) % 160) as f64 / 100.0 - 0.3;
                let expected = if let Some(points) = model.get_mut(k) {
                    if points.last().unwrap().at >= instant {
                        RecordResult::NonIncreasing
                    } else {
                        points.push(UsagePoint {
                            at: instant,
                            used: value.clamp(0.0, 1.0),
                        });
                        let dropped = points.len() > 5;
                        if dropped {
                            points.remove(0);
                        }
                        RecordResult::Stored {
                            evicted: None,
                            dropped_oldest: dropped,
                        }
                    }
                } else {
                    let victim = if model.len() == 7 {
                        let (old_key, old_points) = model
                            .iter()
                            .min_by(|(ka, va), (kb, vb)| {
                                (va.last().unwrap().at, *ka).cmp(&(vb.last().unwrap().at, *kb))
                            })
                            .unwrap();
                        if (instant, k) <= (old_points.last().unwrap().at, old_key) {
                            None
                        } else {
                            Some(old_key.clone())
                        }
                    } else {
                        None
                    };
                    if model.len() == 7 && victim.is_none() {
                        RecordResult::BelowCapacityCutoff
                    } else {
                        if let Some(old) = &victim {
                            model.remove(old);
                        }
                        model.insert(
                            k.clone(),
                            vec![UsagePoint {
                                at: instant,
                                used: value.clamp(0.0, 1.0),
                            }],
                        );
                        RecordResult::Stored {
                            evicted: victim,
                            dropped_oldest: false,
                        }
                    }
                };
                assert_eq!(actual.record(k, value, instant), expected, "step {step}");
            }
        }
        assert_eq!(actual.series_count(), model.len(), "step {step}");
        assert_eq!(
            actual.total_samples(),
            model.values().map(Vec::len).sum::<usize>(),
            "step {step}"
        );
        assert!(actual.series_count() <= 7 && actual.total_samples() <= 35);
        for key in &keys {
            assert_eq!(
                actual.points(key),
                model.get(key).cloned().unwrap_or_default(),
                "step {step}"
            );
        }
    }
}

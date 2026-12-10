use chrono::{Duration, TimeZone, Utc};
use quotra_app_core::{sample, CatalogEntry, ProviderState};
use quotra_core::{ForecastStatus, UsageHistory, UsageWindow};
use quotra_forecast_ui::{present, ForecastView, PresentationPolicy, UnknownReason, UsageSeverity};
use quotra_providers::{ProviderSnapshot, WindowUsage};

const KEY: &str = "synthetic-account-a-window";
fn now() -> chrono::DateTime<chrono::FixedOffset> {
    Utc.with_ymd_and_hms(2026, 1, 2, 12, 0, 0)
        .unwrap()
        .fixed_offset()
}
fn state(used: f64) -> ProviderState {
    let mut s = ProviderState::new(
        CatalogEntry {
            name: "synthetic provider".into(),
            ..Default::default()
        },
        true,
    );
    s.primary = Some(WindowUsage {
        used,
        resets_at: None,
    });
    s.history_key = Some(KEY.into());
    s.updated_at = Some(now().to_utc());
    s
}
fn add(h: &UsageHistory, key: &str, w: UsageWindow, m: i64, used: f64) {
    h.record(key, w, used, now() - Duration::minutes(m));
}
fn view(s: &ProviderState, h: &UsageHistory, key: Option<&str>) -> quotra_forecast_ui::CellModel {
    present(s, h, key, now(), &PresentationPolicy::default())
}
fn reason(v: &quotra_forecast_ui::CellModel) -> UnknownReason {
    match &v.forecast {
        ForecastView::Unknown { reason, .. } => *reason,
        x => panic!("expected unknown, got {x:?}"),
    }
}
fn status(v: &quotra_forecast_ui::CellModel) -> ForecastStatus {
    match &v.forecast {
        ForecastView::Known(x) => x.status,
        x => panic!("expected known, got {x:?}"),
    }
}

#[test]
fn insufficient_samples_and_original_hover() {
    let h = UsageHistory::new();
    let s = state(0.425);
    let v = view(&s, &h, Some(KEY));
    assert_eq!(reason(&v), UnknownReason::InsufficientSamples);
    assert!(v.visible);
    assert_eq!(v.default_text, "측정 중");
    assert_eq!(v.hover_text, "남음 57% · 리셋 정보 없음");
    assert_eq!(v.severity, Some(UsageSeverity::Normal));
    assert!(v.tooltip.contains("표본 0개"));
    add(&h, KEY, UsageWindow::Primary, 5, 0.40);
    assert_eq!(
        reason(&view(&s, &h, Some(KEY))),
        UnknownReason::InsufficientSamples
    );
    add(&h, KEY, UsageWindow::Primary, 0, 0.425);
    assert_eq!(
        reason(&view(&s, &h, Some(KEY))),
        UnknownReason::InsufficientSamples
    );
}

#[test]
fn rising_idle_depleted_and_reset_first() {
    let h = UsageHistory::new();
    add(&h, KEY, UsageWindow::Primary, 20, 0.2);
    add(&h, KEY, UsageWindow::Primary, 10, 0.3);
    add(&h, KEY, UsageWindow::Primary, 0, 0.4);
    let mut s = state(0.4);
    let v = view(&s, &h, Some(KEY));
    assert_eq!(status(&v), ForecastStatus::Depleting);
    assert!(v.default_text.starts_with("10%/10분 → "));
    s.primary.as_mut().unwrap().resets_at = Some((now() + Duration::minutes(10)).to_utc());
    let v = view(&s, &h, Some(KEY));
    assert_eq!(status(&v), ForecastStatus::ResetsFirst);
    assert_eq!(v.default_text, "리셋 먼저");
    assert_eq!(v.hover_text, "남음 60% · 리셋 10분");
    s.primary.as_mut().unwrap().resets_at = None;
    s.primary.as_mut().unwrap().used = 1.0;
    let v = view(&s, &h, Some(KEY));
    assert_eq!(status(&v), ForecastStatus::Depleted);
    assert_eq!(v.default_text, "소진됨");
    assert_eq!(v.severity, Some(UsageSeverity::Critical));
    let flat = UsageHistory::new();
    add(&flat, KEY, UsageWindow::Primary, 10, 0.4);
    add(&flat, KEY, UsageWindow::Primary, 0, 0.4);
    assert_eq!(
        view(&state(0.4), &flat, Some(KEY)).default_text,
        "소모 없음"
    );
}

#[test]
fn reset_drop_and_large_gap_cut_old_samples() {
    let reset = UsageHistory::new();
    for (m, u) in [(40, 0.5), (30, 0.6), (20, 0.1), (10, 0.2), (0, 0.3)] {
        add(&reset, KEY, UsageWindow::Primary, m, u);
    }
    let v = view(&state(0.3), &reset, Some(KEY));
    match v.forecast {
        ForecastView::Known(r) => {
            assert_eq!(r.sample_count, 3);
            assert_eq!(r.status, ForecastStatus::Depleting);
        }
        _ => panic!(),
    }
    let gap = UsageHistory::new();
    for (m, u) in [(100, 0.1), (90, 0.2), (10, 0.3), (0, 0.4)] {
        add(&gap, KEY, UsageWindow::Primary, m, u);
    }
    let v = view(&state(0.4), &gap, Some(KEY));
    match v.forecast {
        ForecastView::Known(r) => assert_eq!(r.sample_count, 2),
        _ => panic!(),
    }
}

#[test]
fn identities_are_exact_and_secondary_never_substitutes() {
    let h = UsageHistory::new();
    for key in [KEY, "synthetic-account-b-window"] {
        add(&h, key, UsageWindow::Secondary, 10, 0.1);
        add(&h, key, UsageWindow::Secondary, 0, 0.8);
    }
    add(
        &h,
        "synthetic-account-b-window",
        UsageWindow::Primary,
        10,
        0.1,
    );
    add(
        &h,
        "synthetic-account-b-window",
        UsageWindow::Primary,
        0,
        0.8,
    );
    let mut s = state(0.4);
    s.secondary = Some(WindowUsage {
        used: 0.99,
        resets_at: Some(now().to_utc()),
    });
    assert_eq!(
        reason(&view(&s, &h, Some(KEY))),
        UnknownReason::InsufficientSamples
    );
    assert_eq!(
        reason(&view(&s, &h, Some("synthetic-account-b-window"))),
        UnknownReason::IdentityMismatch
    );
    assert_eq!(reason(&view(&s, &h, None)), UnknownReason::MissingIdentity);
    s.history_key = None;
    assert_eq!(
        reason(&view(&s, &h, Some(KEY))),
        UnknownReason::MissingIdentity
    );
    s.primary = None;
    let v = view(&s, &h, Some(KEY));
    assert!(!v.visible);
    assert!(v.hover_text.is_empty());
    assert_eq!(reason(&v), UnknownReason::MissingPrimary);
}

#[test]
fn old_missing_and_future_data_are_unknown_and_errors_do_not_leak() {
    let h = UsageHistory::new();
    add(&h, KEY, UsageWindow::Primary, 40, 0.1);
    add(&h, KEY, UsageWindow::Primary, 31, 0.2);
    let mut s = state(0.2);
    assert_eq!(
        reason(&view(&s, &h, Some(KEY))),
        UnknownReason::StaleHistory
    );
    s.updated_at = Some((now() - Duration::minutes(31)).to_utc());
    assert_eq!(
        reason(&view(&s, &h, Some(KEY))),
        UnknownReason::StaleObservation
    );
    s.updated_at = Some((now() + Duration::minutes(1)).to_utc());
    assert_eq!(
        reason(&view(&s, &h, Some(KEY))),
        UnknownReason::FutureObservation
    );
    s.updated_at = None;
    assert_eq!(
        reason(&view(&s, &h, Some(KEY))),
        UnknownReason::MissingTimestamp
    );
    s.updated_at = Some(now().to_utc());
    s.error = Some("synthetic-secret-token".into());
    s.note = "synthetic-secret-note".into();
    s.catalog.name = "synthetic-secret-name".into();
    let v = view(&s, &h, Some(KEY));
    assert!(v.tooltip.contains("조회 실패 · 이전 성공 값을 유지합니다"));
    assert!(!format!("{v:?}").contains("synthetic-secret"));
}

#[test]
fn time_boundaries_clamping_and_reset_display() {
    let h = UsageHistory::new();
    let mut s = state(0.3);
    let p = s.primary.as_mut().unwrap();
    p.resets_at = Some((now() + Duration::seconds(1)).to_utc());
    assert_eq!(view(&s, &h, Some(KEY)).hover_text, "남음 70% · 리셋 1분");
    s.primary.as_mut().unwrap().resets_at =
        Some((now() + Duration::hours(26) + Duration::minutes(10)).to_utc());
    assert_eq!(
        view(&s, &h, Some(KEY)).hover_text,
        "남음 70% · 리셋 1일 2시간"
    );
    s.primary.as_mut().unwrap().resets_at = Some(now().to_utc());
    let v = view(&s, &h, Some(KEY));
    assert_eq!(v.hover_text, "남음 70% · 리셋 곧 리셋");
    assert_eq!(reason(&v), UnknownReason::ResetPassed);
    s.primary.as_mut().unwrap().resets_at = None;
    s.primary.as_mut().unwrap().used = f64::NAN;
    assert!(!view(&s, &h, Some(KEY)).visible);
    assert_eq!(
        reason(&view(&s, &h, Some(KEY))),
        UnknownReason::InvalidUsage
    );
}

#[test]
fn fresh_error_keeps_estimate_but_never_exposes_arbitrary_strings() {
    let h = UsageHistory::new();
    add(&h, KEY, UsageWindow::Primary, 10, 0.2);
    add(&h, KEY, UsageWindow::Primary, 0, 0.3);
    let mut s = state(0.3);
    s.error = Some("synthetic-secret-error".into());
    s.note = "synthetic-secret-note".into();
    s.primary_label = "synthetic-secret-label".into();
    let v = view(&s, &h, Some(KEY));
    assert_eq!(status(&v), ForecastStatus::Depleting);
    assert!(v.tooltip.contains("이전 성공 값을 유지합니다"));
    assert!(!format!("{v:?}").contains("synthetic-secret"));
}

#[test]
fn new_or_future_samples_must_not_rewrite_an_older_snapshot() {
    let h = UsageHistory::new();
    add(&h, KEY, UsageWindow::Primary, 30, 0.1);
    add(&h, KEY, UsageWindow::Primary, 20, 0.2);
    add(&h, KEY, UsageWindow::Primary, 10, 0.9);
    add(&h, KEY, UsageWindow::Primary, -10, 1.0);
    let mut s = state(0.2);
    s.updated_at = Some((now() - Duration::minutes(20)).to_utc());
    match view(&s, &h, Some(KEY)).forecast {
        ForecastView::Known(r) => {
            assert_eq!(r.sample_count, 2);
            assert!((r.rate_per_hour - 0.6).abs() < 1e-9);
        }
        v => panic!("{v:?}"),
    }
}

#[test]
fn far_invalid_history_and_policy_are_explicit() {
    let h = UsageHistory::new();
    add(&h, KEY, UsageWindow::Primary, 10, 0.1);
    add(&h, KEY, UsageWindow::Primary, 0, 0.10085);
    let mut s = state(0.10085);
    assert_eq!(view(&s, &h, Some(KEY)).default_text, "여유");
    assert_eq!(status(&view(&s, &h, Some(KEY))), ForecastStatus::Far);
    let bad = UsageHistory::new();
    add(&bad, KEY, UsageWindow::Primary, 10, f64::NAN);
    add(&bad, KEY, UsageWindow::Primary, 0, 0.2);
    assert_eq!(
        reason(&view(&s, &bad, Some(KEY))),
        UnknownReason::InvalidHistory
    );
    let invalid = PresentationPolicy {
        max_age: Duration::zero(),
    };
    assert_eq!(
        reason(&present(&s, &h, Some(KEY), now(), &invalid)),
        UnknownReason::InvalidPolicy
    );
    s.primary.as_mut().unwrap().used = 0.7;
    assert_eq!(view(&s, &h, Some(KEY)).severity, Some(UsageSeverity::Watch));
}

#[test]
fn app_state_and_sampler_feed_the_adapter_without_crossing_accounts() {
    let h = UsageHistory::new();
    let mut s = ProviderState::new(CatalogEntry::default(), true);
    let apply =
        |s: &mut ProviderState, key: &str, used: f64, at: chrono::DateTime<chrono::FixedOffset>| {
            let snapshot = ProviderSnapshot {
                history_key: Some(key.into()),
                primary: Some(WindowUsage {
                    used,
                    resets_at: None,
                }),
                secondary: Some(WindowUsage {
                    used: 0.99,
                    resets_at: None,
                }),
                captured_at: Some(at.to_utc()),
                ..Default::default()
            };
            assert!(s.apply(s.revision(), snapshot, at.to_utc()));
        };
    for (minute, used) in [(10, 0.2), (0, 0.3)] {
        apply(&mut s, KEY, used, now() - Duration::minutes(minute));
        assert!(sample(&h, &[s.clone()], now().to_utc()));
    }
    assert_eq!(status(&view(&s, &h, Some(KEY))), ForecastStatus::Depleting);
    s.clear_values();
    let other = "synthetic-account-b-window";
    apply(&mut s, other, 0.8, now());
    assert!(sample(&h, &[s.clone()], now().to_utc()));
    assert_eq!(
        reason(&view(&s, &h, Some(other))),
        UnknownReason::InsufficientSamples
    );
    assert_eq!(
        reason(&view(&s, &h, Some(KEY))),
        UnknownReason::IdentityMismatch
    );
}

#[test]
fn zero_usage_and_exact_age_boundary_are_valid() {
    let h = UsageHistory::new();
    add(&h, KEY, UsageWindow::Primary, 30, 0.0);
    add(&h, KEY, UsageWindow::Primary, 20, 0.0);
    let mut s = state(0.0);
    s.updated_at = Some((now() - Duration::minutes(30)).to_utc());
    // Only the observation at -30 is eligible for this snapshot.
    assert_eq!(
        reason(&view(&s, &h, Some(KEY))),
        UnknownReason::InsufficientSamples
    );
    s.updated_at = Some((now() - Duration::minutes(20)).to_utc());
    let v = view(&s, &h, Some(KEY));
    assert_eq!(v.remaining, Some(1.0));
    assert_eq!(v.hover_text, "남음 100% · 리셋 정보 없음");
    assert_eq!(status(&v), ForecastStatus::Idle);
}

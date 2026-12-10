//! Pure, identity-scoped presentation of the primary quota window.
//! The caller supplies a trustworthy key and a clock; no I/O is performed.
use chrono::{DateTime, Duration, FixedOffset};
use quotra_app_core::ProviderState;
use quotra_core::{
    compute, duration, forecast_short, ForecastResult, ForecastStatus, UsageHistory, UsageWindow,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownReason {
    MissingPrimary,
    InvalidUsage,
    MissingIdentity,
    IdentityMismatch,
    MissingTimestamp,
    FutureObservation,
    StaleObservation,
    ResetPassed,
    StaleHistory,
    InvalidHistory,
    InsufficientSamples,
    InvalidPolicy,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ForecastView {
    Known(ForecastResult),
    Unknown {
        reason: UnknownReason,
        sample_count: usize,
        sample_span: Duration,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageSeverity {
    Normal,
    Watch,
    Critical,
}

/// Maximum accepted age of *both* the observation and latest eligible sample.
/// Must be strictly positive; otherwise forecasting is unknown.
#[derive(Debug, Clone, Copy)]
pub struct PresentationPolicy {
    pub max_age: Duration,
}
impl Default for PresentationPolicy {
    fn default() -> Self {
        Self {
            max_age: Duration::minutes(30),
        }
    }
}

/// The strings contain no copied provider, account, key, note or error text.
/// `visible` follows the original widget's primary-only cell filter.
#[derive(Debug, Clone, PartialEq)]
pub struct CellModel {
    pub visible: bool,
    pub remaining: Option<f64>,
    pub severity: Option<UsageSeverity>,
    pub forecast: ForecastView,
    pub default_text: String,
    pub hover_text: String,
    pub tooltip: String,
    pub accessibility_text: String,
}

fn unknown(reason: UnknownReason) -> ForecastView {
    ForecastView::Unknown {
        reason,
        sample_count: 0,
        sample_span: Duration::zero(),
    }
}

/// Convert one runtime provider and one exact explicitly supplied history identity.
/// The caller must establish that this key is nonsecret, stable for precisely one
/// account/quota/window, and matches the current accepted observation. A mere
/// equality check cannot prove that provenance; see README for the contract.
pub fn present(
    state: &ProviderState,
    history: &UsageHistory,
    safe_series_identity: Option<&str>,
    now: DateTime<FixedOffset>,
    policy: &PresentationPolicy,
) -> CellModel {
    let primary = state.primary.as_ref();
    let valid = primary.filter(|p| p.used.is_finite());
    let remaining = valid.map(|p| (1.0 - p.used).clamp(0.0, 1.0));
    let severity = valid.map(|p| {
        if p.used >= 0.9 {
            UsageSeverity::Critical
        } else if p.used >= 0.7 {
            UsageSeverity::Watch
        } else {
            UsageSeverity::Normal
        }
    });
    let visible = valid.is_some();
    let forecast = if primary.is_none() {
        unknown(UnknownReason::MissingPrimary)
    } else if valid.is_none() {
        unknown(UnknownReason::InvalidUsage)
    } else {
        let p = valid.unwrap();
        let key = safe_series_identity.filter(|s| !s.trim().is_empty());
        let state_key = state
            .history_key
            .as_deref()
            .filter(|s| !s.trim().is_empty());
        if let (Some(key), Some(state_key)) = (key, state_key) {
            if key != state_key {
                unknown(UnknownReason::IdentityMismatch)
            } else if policy.max_age <= Duration::zero() {
                unknown(UnknownReason::InvalidPolicy)
            } else if let Some(captured) = state.updated_at {
                let captured = captured.fixed_offset();
                if captured > now {
                    unknown(UnknownReason::FutureObservation)
                } else if now - captured > policy.max_age {
                    unknown(UnknownReason::StaleObservation)
                } else if p.resets_at.is_some_and(|at| at <= now.to_utc()) {
                    unknown(UnknownReason::ResetPassed)
                } else {
                    // Exclude observations newer than the snapshot and anything outside
                    // the forecaster's three-hour lookback; never query other identities.
                    let points: Vec<_> = history
                        .points(key, UsageWindow::Primary)
                        .into_iter()
                        .filter(|p| p.at <= captured && p.at >= now - Duration::hours(3))
                        .collect();
                    if points.iter().any(|p| !p.used.is_finite()) {
                        unknown(UnknownReason::InvalidHistory)
                    } else if points.last().is_some_and(|p| now - p.at > policy.max_age) {
                        unknown(UnknownReason::StaleHistory)
                    } else {
                        let result = compute(
                            &points,
                            p.used,
                            now,
                            p.resets_at.map(|t| t.fixed_offset()),
                            None,
                        );
                        if result.status == ForecastStatus::Collecting {
                            ForecastView::Unknown {
                                reason: UnknownReason::InsufficientSamples,
                                sample_count: result.sample_count,
                                sample_span: result.sample_span,
                            }
                        } else {
                            ForecastView::Known(result)
                        }
                    }
                }
            } else {
                unknown(UnknownReason::MissingTimestamp)
            }
        } else {
            unknown(UnknownReason::MissingIdentity)
        }
    };

    let default_text = if !visible {
        String::new()
    } else {
        match &forecast {
            ForecastView::Known(result) => forecast_short(result, now),
            ForecastView::Unknown { .. } => "측정 중".into(),
        }
    };
    let hover_text = match (remaining, valid) {
        (Some(value), Some(p)) => {
            let reset = match p.resets_at {
                None => "정보 없음".to_owned(),
                Some(at) if at <= now.to_utc() => "곧 리셋".to_owned(),
                Some(at) => duration(at.fixed_offset() - now),
            };
            format!(
                "남음 {}% · 리셋 {reset}",
                (value * 100.0).round_ties_even() as u32
            )
        }
        _ => String::new(),
    };
    let status = if state.error.is_some() {
        if state.primary.is_some() || state.secondary.is_some() {
            "조회 실패 · 이전 성공 값을 유지합니다"
        } else {
            "연결 확인 필요"
        }
    } else {
        state.status_text()
    };
    let updated = state
        .updated_at
        .map(|at| {
            format!(
                "마지막 성공 {}",
                at.with_timezone(now.offset()).format("%Y-%m-%d %H:%M")
            )
        })
        .unwrap_or_else(|| "성공한 조회 없음".into());
    let stale = state
        .updated_at
        .is_some_and(|at| now - at.fixed_offset() > policy.max_age);
    let mut tooltip = format!("{status}\n{updated}");
    if stale {
        tooltip.push_str("\n오래된 값 · 예측을 표시하지 않습니다");
    }
    if let ForecastView::Unknown {
        reason: UnknownReason::InsufficientSamples,
        sample_count,
        sample_span,
    } = &forecast
    {
        let minutes = sample_span.num_milliseconds() as f64 / 60_000.0;
        let mut span = format!("{minutes:.1}");
        if span.ends_with(".0") {
            span.truncate(span.len() - 2);
        }
        tooltip.push_str(&format!("\n예측은 사용량을 10분 이상 측정한 뒤 표시됩니다. 현재 {span}분, 표본 {sample_count}개."));
    }
    let accessibility_text = if visible {
        format!("{hover_text} · {default_text}")
    } else {
        status.into()
    };
    CellModel {
        visible,
        remaining,
        severity,
        forecast,
        default_text,
        hover_text,
        tooltip,
        accessibility_text,
    }
}

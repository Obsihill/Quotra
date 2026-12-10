use chrono::{DateTime, Duration, FixedOffset};
use crate::UsagePoint;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForecastStatus { Collecting, Idle, Depleting, ResetsFirst, Far, Depleted }

#[derive(Debug, Clone)]
pub struct ForecastOptions {
    pub recent_window: Duration,
    pub min_samples: usize,
    pub min_span: Duration,
    pub idle_rate_per_hour: f64,
    pub far_horizon: Duration,
    pub reset_drop_threshold: f64,
    pub max_gap_ratio: f64,
}
impl Default for ForecastOptions {
    fn default() -> Self {
        Self { recent_window: Duration::hours(3), min_samples: 2, min_span: Duration::minutes(10),
            idle_rate_per_hour: 0.005, far_horizon: Duration::days(7), reset_drop_threshold: 0.05, max_gap_ratio: 4.0 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ForecastResult {
    pub status: ForecastStatus,
    pub rate_per_hour: f64,
    pub depletes_at: Option<DateTime<FixedOffset>>,
    pub time_left: Option<Duration>,
    pub sample_count: usize,
    pub sample_span: Duration,
}
impl ForecastResult {
    pub fn rate_per_10_minutes(&self) -> f64 { self.rate_per_hour / 6.0 }
}
fn seconds(d: Duration) -> f64 {
    d.num_seconds() as f64 + d.subsec_nanos() as f64 / 1e9
}

/// Calculates a linear least-squares usage rate after the latest reset or gap.
/// `options = None` uses the same defaults as the original application.
pub fn compute(points: &[UsagePoint], used_now: f64, now: DateTime<FixedOffset>,
               reset_at: Option<DateTime<FixedOffset>>, options: Option<&ForecastOptions>) -> ForecastResult {
    let default = ForecastOptions::default();
    let opt = options.unwrap_or(&default);
    let used_now = used_now.clamp(0.0, 1.0);
    let floor = now - opt.recent_window;
    let mut recent: Vec<UsagePoint> = points.iter().copied().filter(|p| p.at <= now && p.at >= floor).collect();
    recent.sort_by_key(|p| p.at);
    let mut gaps: Vec<f64> = recent.windows(2).map(|w| seconds(w[1].at - w[0].at)).filter(|g| *g > 0.0).collect();
    gaps.sort_by(f64::total_cmp);
    let median = if gaps.is_empty() { 0.0 } else if gaps.len() % 2 == 1 { gaps[gaps.len()/2] }
        else { (gaps[gaps.len()/2-1] + gaps[gaps.len()/2])/2.0 };
    let limit = median * opt.max_gap_ratio;
    let mut start = 0;
    for i in 1..recent.len() {
        if recent[i].used < recent[i-1].used - opt.reset_drop_threshold ||
            (limit > 0.0 && seconds(recent[i].at - recent[i-1].at) > limit) { start = i; }
    }
    if start > 0 { recent.drain(..start); }
    let span = if recent.len() >= 2 { recent.last().unwrap().at - recent[0].at } else { Duration::zero() };
    let base = |status, rate, at, left| ForecastResult { status, rate_per_hour: rate, depletes_at: at,
        time_left: left, sample_count: recent.len(), sample_span: span };
    if recent.len() < opt.min_samples || span < opt.min_span || recent.is_empty() {
        return base(ForecastStatus::Collecting, 0.0, None, None);
    }
    let t0 = recent[0].at;
    let n = recent.len() as f64;
    let mean_x = recent.iter().map(|p| seconds(p.at - t0) / 3600.0).sum::<f64>() / n;
    let mean_y = recent.iter().map(|p| p.used).sum::<f64>() / n;
    let mut numerator = 0.0;
    let mut denominator = 0.0;
    for p in &recent {
        let x = seconds(p.at - t0) / 3600.0 - mean_x;
        numerator += x * (p.used - mean_y);
        denominator += x * x;
    }
    let rate = if denominator <= 0.0 { 0.0 } else { (numerator / denominator).max(0.0) };
    if used_now >= 1.0 { return base(ForecastStatus::Depleted, rate, None, None); }
    if rate < opt.idle_rate_per_hour { return base(ForecastStatus::Idle, rate, None, None); }
    // System.TimeSpan has 100 ns ticks and rounds computed durations to ticks.
    let ticks = ((1.0 - used_now) / rate * 36_000_000_000.0).round_ties_even();
    let ticks = ticks as i64;
    let left = Duration::seconds(ticks / 10_000_000) + Duration::nanoseconds((ticks % 10_000_000) * 100);
    let at = now + left;
    let status = if reset_at.is_some_and(|reset| reset <= at) { ForecastStatus::ResetsFirst }
        else if left > opt.far_horizon { ForecastStatus::Far } else { ForecastStatus::Depleting };
    base(status, rate, Some(at), Some(left))
}

/// Korean rate text, in percentage of quota per ten minutes.
pub fn forecast_rate(result: &ForecastResult) -> String {
    let per10 = result.rate_per_10_minutes() * 100.0;
    if per10 <= 0.0 { return "0%/10분".into(); }
    let precision = if per10 < 0.1 { 3 } else if per10 < 1.0 { 2 } else { 1 };
    let mut number = format!("{per10:.precision$}");
    if number.contains('.') { while number.ends_with('0') { number.pop(); } if number.ends_with('.') { number.pop(); } }
    format!("{number}%/10분")
}

pub fn forecast_short(result: &ForecastResult, now: DateTime<FixedOffset>) -> String {
    match result.status {
        ForecastStatus::Depleting => format!("{} → {}", forecast_rate(result), remaining(result.depletes_at, now)),
        ForecastStatus::ResetsFirst => "리셋 먼저".into(),
        ForecastStatus::Idle => "소모 없음".into(),
        ForecastStatus::Far => "여유".into(),
        ForecastStatus::Depleted => "소진됨".into(),
        ForecastStatus::Collecting => "측정 중".into(),
    }
}
pub fn forecast_detail(result: &ForecastResult, now: DateTime<FixedOffset>) -> String {
    match result.status {
        ForecastStatus::Depleting => format!("{} 소모 · 소진까지 {}", forecast_rate(result), remaining(result.depletes_at, now)),
        ForecastStatus::ResetsFirst => format!("{} 소모 · 현재 속도의 소진 예상은 {} 이지만 리셋이 먼저", forecast_rate(result), remaining(result.depletes_at, now)),
        ForecastStatus::Idle => format!("소모 없음 (표본 {}개, {})", result.sample_count, duration(result.sample_span)),
        ForecastStatus::Far => format!("{} 소모 · 고갈까지 {} 이상", forecast_rate(result), duration(result.time_left.unwrap_or_default())),
        ForecastStatus::Depleted => "이미 소진됨".into(),
        ForecastStatus::Collecting => format!("측정 중 (표본 {}개, {})", result.sample_count, duration(result.sample_span)),
    }
}
fn remaining(at: Option<DateTime<FixedOffset>>, now: DateTime<FixedOffset>) -> String {
    let Some(at) = at else { return "—".into() };
    let mut text = duration((at - now).max(Duration::zero()));
    if text.ends_with(" 0분") {
        // Match C# `duration[..^4]` exactly, including its extra removed character.
        text = text.chars().take(text.chars().count().saturating_sub(4)).collect();
    }
    format!("{text} 남음")
}
/// Source-compatible Korean duration formatting, including minimum one minute.
pub fn duration(span: Duration) -> String {
    let secs = span.num_seconds();
    if span >= Duration::days(1) { return format!("{}일 {}시간", secs / 86400, (secs / 3600) % 24); }
    if span >= Duration::hours(1) { format!("{}시간 {}분", secs / 3600, (secs / 60) % 60) }
    else { format!("{}분", ((secs / 60) % 60).max(1)) }
}

use chrono::{DateTime, Duration, FixedOffset, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::Path, sync::Mutex};

pub const MAX_SAMPLES_PER_SERIES: usize = 1008;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UsageWindow { Primary, Secondary }

impl UsageWindow {
    pub fn as_str(self) -> &'static str {
        match self { Self::Primary => "Primary", Self::Secondary => "Secondary" }
    }
}

fn default_at() -> DateTime<FixedOffset> {
    Utc.with_ymd_and_hms(1, 1, 1, 0, 0, 0).single().unwrap().fixed_offset()
}

/// The JSON field names deliberately match the original System.Text.Json DTO.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct UsagePoint {
    #[serde(default = "default_at")]
    pub at: DateTime<FixedOffset>,
    #[serde(default)]
    pub used: f64,
}

/// A thread-safe history. Retention is only applied when `prune` is called,
/// just as in the original. Loading does not apply the per-series cap.
#[derive(Debug)]
pub struct UsageHistory {
    series: Mutex<BTreeMap<String, Vec<UsagePoint>>>,
    pub retention: Duration,
}

impl Default for UsageHistory {
    fn default() -> Self {
        Self { series: Mutex::new(BTreeMap::new()), retention: Duration::days(7) }
    }
}

impl UsageHistory {
    pub fn new() -> Self { Self::default() }
    pub fn key(provider_id: &str, window: UsageWindow) -> String {
        format!("{}|{}", provider_id, window.as_str())
    }
    pub fn total_samples(&self) -> usize {
        self.series.lock().unwrap().values().map(Vec::len).sum()
    }
    /// Reject non-increasing timestamps, clamp used, then enforce the 1008 cap.
    pub fn record(&self, provider_id: &str, window: UsageWindow, used: f64, at: DateTime<FixedOffset>) {
        let mut guard = self.series.lock().unwrap();
        let list = guard.entry(Self::key(provider_id, window)).or_default();
        if list.last().is_some_and(|p| at <= p.at) { return; }
        list.push(UsagePoint { at, used: used.clamp(0.0, 1.0) });
        if list.len() > MAX_SAMPLES_PER_SERIES {
            list.drain(..list.len() - MAX_SAMPLES_PER_SERIES);
        }
    }
    pub fn points(&self, provider_id: &str, window: UsageWindow) -> Vec<UsagePoint> {
        self.series.lock().unwrap().get(&Self::key(provider_id, window)).cloned().unwrap_or_default()
    }
    pub fn prune(&self, now: DateTime<FixedOffset>) {
        let floor = now - self.retention;
        for list in self.series.lock().unwrap().values_mut() {
            list.retain(|p| p.at >= floor);
        }
    }
    /// Missing file returns an empty history with no warning; malformed or
    /// unreadable files return an empty history with a Korean warning.
    pub fn load(path: impl AsRef<Path>) -> (Self, Option<String>) {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (Self::new(), None),
            Err(e) => return (Self::new(), Some(load_warning(io_exception_name(&e)))),
        };
        let parsed: Option<BTreeMap<String, Vec<UsagePoint>>> = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => return (Self::new(), Some(load_warning("JsonException"))),
        };
        let mut series = parsed.unwrap_or_default();
        for list in series.values_mut() {
            for point in list.iter_mut() { point.used = point.used.clamp(0.0, 1.0); }
            list.sort_by_key(|p| p.at);
        }
        (Self { series: Mutex::new(series), ..Self::new() }, None)
    }
    /// Saves to `path.tmp` and replaces the target. Returns an error string,
    /// never a fatal I/O error, matching the source's best-effort persistence.
    pub fn save(&self, path: impl AsRef<Path>) -> Option<String> {
        let path = path.as_ref();
        let result = (|| -> io::Result<()> {
            let mut snapshot = self.series.lock().unwrap().clone();
            for list in snapshot.values_mut() {
                for point in list {
                    point.used = (point.used * 10000.0).round_ties_even() / 10000.0;
                    if !point.used.is_finite() {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "non-finite usage value"));
                    }
                }
            }
            if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) { fs::create_dir_all(dir)?; }
            let mut tmp = path.as_os_str().to_os_string();
            tmp.push(".tmp");
            let json = serde_json::to_vec(&snapshot).map_err(io::Error::other)?;
            fs::write(&tmp, json)?;
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        result.err().map(|e| format!("{}: {}", io_exception_name(&e), e))
    }
}

fn load_warning(name: &str) -> String {
    format!("사용 이력을 읽지 못했습니다 ({name}) — 빈 이력으로 시작합니다.")
}
fn io_exception_name(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::PermissionDenied => "UnauthorizedAccessException",
        _ => "IOException",
    }
}

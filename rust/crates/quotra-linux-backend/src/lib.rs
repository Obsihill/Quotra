//! Linux backend. Construction in Demo is entirely synthetic; Live is explicit.
mod forecast;
pub use forecast::Forecast;
mod credit;
mod codex_bound;
mod claude_bound;
mod claude_desktop;
mod key_bound;
mod secret;

use chrono::Utc;
use quotra_app_core::{CatalogEntry, ProviderState};
use quotra_provider_sources::{SharedStore, SharedTransport};
use quotra_providers::{http::HttpTransport, ProviderSnapshot, WindowUsage};
use key_bound::{CheckedKey, Kind};
use quotra_runtime::{CancellationToken, Coordinator, FetchError, SystemClock, UsageSource};
use std::sync::Arc;
#[cfg(test)]
use std::{path::PathBuf, sync::Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode { Demo, Live }
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String, pub name: String,
    pub primary_label: String, pub secondary_label: String,
    /// Remaining fractions, not percentages or used fractions.
    pub primary: Option<f64>, pub secondary: Option<f64>,
    /// Unix seconds.
    pub primary_reset: Option<i64>, pub secondary_reset: Option<i64>,
    pub status: String,
    pub forecast: Forecast,
}

enum Engine {
    Demo(Vec<Row>),
    LiveBound { coordinator: Coordinator, codex: Arc<codex_bound::BoundCodex>, claude: Arc<claude_bound::BoundClaude>, command: Arc<CheckedKey>, opencode: Arc<CheckedKey> },
    #[cfg(test)] Live { coordinator: Coordinator, codex: Arc<codex_bound::BoundCodex> },
}
pub struct Backend { engine: Engine, credit: credit::Credit }
impl Backend {
    pub fn start(mode: Mode) -> Result<Self, String> {
        match mode {
            Mode::Demo => Ok(Self { engine: Engine::Demo(demo_rows_at(Utc::now().timestamp())?), credit: credit::Credit::demo() }),
            Mode::Live => {
                let catalog = catalog()?;
                let http: SharedTransport = Arc::new(HttpTransport::new().map_err(|_| "HTTPS initialization failed")?);
                let store: SharedStore = Arc::new(secret::SecretService);
                let codex = Arc::new(codex_bound::BoundCodex::system(http.clone()));
                let claude = Arc::new(claude_bound::BoundClaude::system()?);
                let command = Arc::new(CheckedKey::new(http.clone(), store.clone(), Kind::CommandCode));
                let opencode = Arc::new(CheckedKey::new(http.clone(), store, Kind::OpenCode));
                let sources: Vec<(String, Arc<dyn UsageSource>)> = vec![
                    ("codex".into(), sanitized(codex.clone())),
                    ("claude".into(), sanitized(claude.clone())),
                    ("commandcode".into(), sanitized(command.clone())),
                    ("opencode-go".into(), sanitized(opencode.clone())),
                ];
                let mut coordinator = Coordinator::new_without_sampling(catalog, sources, Arc::new(SystemClock::default()))?;
                let credit = credit::Credit::live()?;
                coordinator.start()?;
                Ok(Self { engine: Engine::LiveBound { coordinator, codex, claude, command, opencode }, credit })
            }
        }
    }
    pub fn snapshot(&self) -> Vec<Row> {
        match &self.engine {
            Engine::Demo(rows) => rows.clone(),
            Engine::LiveBound { coordinator, codex, claude, command, opencode } => live_bound_rows(coordinator, codex, Some(claude), Some((command, opencode))),
            #[cfg(test)] Engine::Live { coordinator, codex } => live_rows(coordinator, codex),
        }
    }
    pub fn refresh(&self) {
        match &self.engine {
            Engine::LiveBound { coordinator, codex, claude, command, opencode } => {
                command.invalidate(); opencode.invalidate();
                claude.invalidate();
                let _ = coordinator.clear_values("claude");
                let _ = coordinator.clear_values("commandcode");
                let _ = coordinator.clear_values("opencode-go");
                refresh_codex(coordinator, codex);
            }
            #[cfg(test)] Engine::Live { coordinator, codex } => refresh_codex(coordinator, codex),
            Engine::Demo(_) => (),
        }
        self.credit.refresh();
    }
    /// Non-joining. In-progress blocking I/O may continue until its own timeout.
    pub fn shutdown(&mut self) {
        match &mut self.engine {
            Engine::LiveBound { coordinator, codex, claude, command, opencode } => { codex.invalidate(); claude.close(); command.invalidate(); opencode.invalidate(); coordinator.shutdown_detached(); }
            #[cfg(test)] Engine::Live { coordinator, codex } => { codex.invalidate(); coordinator.shutdown_detached(); }
            Engine::Demo(_) => (),
        }
        self.credit.shutdown();
    }
    pub fn credit(&self) -> Option<String> { self.credit.get() }
}
impl Drop for Backend { fn drop(&mut self) { self.shutdown(); } }

fn refresh_codex(coordinator: &Coordinator, codex: &codex_bound::BoundCodex) {
    codex.invalidate();
    let _ = coordinator.clear_values("codex");
    let _ = coordinator.request_refresh();
}
#[cfg(test)]
fn live_rows(coordinator: &Coordinator, codex: &codex_bound::BoundCodex) -> Vec<Row> {
    live_bound_rows(coordinator, codex, None, None)
}
fn live_bound_rows(coordinator: &Coordinator, codex: &codex_bound::BoundCodex, claude: Option<&claude_bound::BoundClaude>, checked: Option<(&CheckedKey, &CheckedKey)>) -> Vec<Row> {
    coordinator.state().providers.iter().map(|state| {
        let mut row = project(state);
        if state.catalog.id == "codex" && (row.primary.is_some() || row.secondary.is_some()) {
            match codex.visibility(&state.note) {
                codex_bound::Visibility::Valid => (),
                result => {
                    row.primary = None; row.secondary = None;
                    row.primary_reset = None; row.secondary_reset = None;
                    row.status = if result == codex_bound::Visibility::Changed {
                        let _ = coordinator.clear_values("codex");
                        "계정 변경 · 다시 조회"
                    } else { "조회 중" }.into();
                }
            }
        }
        if state.catalog.id == "claude" && (row.primary.is_some() || row.secondary.is_some()) && (state.error.is_some() || !claude.is_some_and(|source| source.visible(&state.note))) {
            row.primary = None; row.secondary = None;
            row.primary_reset = None; row.secondary_reset = None;
            row.status = if state.error.is_some() { "조회 오류" } else { "조회 중 또는 값 만료" }.into();
        }
        if row.id == "claude" && state.note.starts_with("quotra-desktop-observation-") {
            if let Some(at) = state.updated_at.filter(|_| row.primary.is_some()) {
                let age = (Utc::now() - at).num_milliseconds();
                if !(0..claude_desktop::MAX_AGE_MS).contains(&age) {
                    row.primary = None;
                    row.secondary = None;
                    row.status = "조회 중 또는 값 만료".into();
                } else {
                    row.status = if age < 60000 { "Desktop · 방금".into() }
                        else { format!("Desktop · {}분 전", age/60000) };
                }
            }
        }
        let checked = checked.and_then(|(command, opencode)| match state.catalog.id.as_str() { "commandcode" => Some(command), "opencode-go" => Some(opencode), _ => None });
        if checked.is_some_and(|source| !source.visible(&state.note)) && (row.primary.is_some() || row.secondary.is_some()) {
            row.primary = None; row.secondary = None;
            row.primary_reset = None; row.secondary_reset = None;
            row.status = "조회 중 또는 값 만료".into();
        }
        if let Some(at) = state.updated_at.filter(|_| state.error.is_none() && (row.primary.is_some() || row.secondary.is_some())) {
            row.forecast = match row.id.as_str() {
                "codex" => codex.forecast(&state.note, &row, at),
                "claude" => claude.map_or(Forecast::Unavailable, |src| src.forecast(&state.note, &row, at)),
                _ => checked.map_or(Forecast::Unavailable, |src| src.forecast(&state.note, &row, at)),
            };
        }
        row
    }).collect()
}

fn catalog() -> Result<Vec<CatalogEntry>, String> {
    quotra_app_core::parse_catalog(include_str!("../../quotra-widget/assets/providers.json")).map_err(|_| "bundled catalog is invalid".into())
}
fn safe_label(label: &str) -> String {
    match label { "월간" | "주간" | "5시간" | "1시간" | "세션" => label, _ => "사용량" }.to_owned()
}
fn visible<'a>(s: &ProviderState, value: &'a Option<WindowUsage>) -> Option<&'a WindowUsage> {
    if !s.linked { return None; }
    value.as_ref().filter(|v| v.used.is_finite())
}
fn project(s: &ProviderState) -> Row {
    let primary = visible(s, &s.primary);
    let secondary = visible(s, &s.secondary);
    let remaining = |w: Option<&WindowUsage>| w.map(|w| 1.0 - w.used.clamp(0.0, 1.0));
    let status = if s.error.is_some() && (primary.is_some() || secondary.is_some()) { "조회 오류 · 이전 값일 수 있음" }
        else if s.error.is_some() { "조회 오류" }
        else if !s.linked && s.note == CODEX_FAILED { "조회 오류" }
        else if !s.linked && s.note == KEY_UNAVAILABLE { "자격 증명 조회 오류" }
        else if !s.linked && s.note == KEY_CHANGED { "계정 변경 · 다시 조회" }
        else if !s.linked && s.note == claude_bound::UNAVAILABLE { "조회 불가" }
        else if !s.linked && s.catalog.id == "claude" && s.note == claude_bound::MISSING_CREDENTIAL { "자격 증명 없음" }
        else if !s.linked { "등록 안 됨" }
        else if s.updated_at.is_some() { "연결됨" } else { "조회 중" };
    Row { forecast: Forecast::Unavailable, id: s.catalog.id.clone(), name: s.catalog.name.clone(), primary_label: safe_label(&s.primary_label), secondary_label: safe_label(&s.secondary_label), primary: remaining(primary), secondary: remaining(secondary), primary_reset: primary.and_then(|w| w.resets_at.map(|t| t.timestamp())), secondary_reset: secondary.and_then(|w| w.resets_at.map(|t| t.timestamp())), status: status.into() }
}
fn demo_rows_at(now: i64) -> Result<Vec<Row>, String> {
    catalog()?.into_iter().filter(|x| x.enabled).map(|entry| {
        let (primary, secondary, pr, sr) = match entry.id.as_str() {
            "codex" => (0.92, 0.86, 424800, 15000),
            "claude" => (0.76, 0.42, 338400, 12000),
            "commandcode" => (0.85, 0.15, 1728000, 7200),
            "opencode-go" => (0.34, 0.05, 1036800, 4200),
            _ => return Err("unknown demo provider".into()),
        };
        let rate: f64 = match entry.id.as_str() { "codex" => 27., "claude" => 28., _ => 37.5 };
        let minutes = (secondary * 6000.0_f64 / rate).round() as i64;
        let forecast = Forecast::Estimate { rate, minutes, resets_first: minutes*60 > sr };
        Ok(Row { forecast, id: entry.id, name: entry.name, primary_label: entry.primary_label, secondary_label: entry.secondary_label, primary: Some(primary), secondary: Some(secondary), primary_reset: now.checked_add(pr), secondary_reset: now.checked_add(sr), status: "시연용 데이터".into() })
    }).collect()
}

fn sanitized(inner: Arc<dyn UsageSource>) -> Arc<dyn UsageSource> { Arc::new(Sanitized(inner)) }
struct Sanitized(Arc<dyn UsageSource>);
impl UsageSource for Sanitized {
    fn fetch(&self, cancel: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
        self.0.fetch(cancel).map(|mut snapshot| { snapshot.history_key = None; snapshot })
    }
}
const KEY_MISSING: &str = "API key missing";
const KEY_UNAVAILABLE: &str = "API key store unavailable";
const KEY_CHANGED: &str = "API key changed";
const CODEX_FAILED: &str = "Codex source refresh failed";
#[cfg(test)]
mod integration_tests;
#[cfg(test)]
mod codex_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;
    use std::time::{Duration, Instant};
    #[test]
    fn demo_is_deterministic_and_complete() {
        let mut a = Backend::start(Mode::Demo).unwrap();
        assert_eq!(demo_rows_at(1_700_000_000).unwrap(), demo_rows_at(1_700_000_000).unwrap());
        let now = Utc::now().timestamp();
        assert!(a.snapshot().iter().all(|row| row.primary_reset.unwrap() > now && row.secondary_reset.unwrap() > now));
        assert_eq!(a.snapshot().len(), 4);
        assert_eq!(a.credit().as_deref(), Some("약 $24.80"));
        let before = a.snapshot(); a.refresh(); assert_eq!(a.snapshot(), before);
        a.shutdown(); a.shutdown();
    }
    #[test]
    fn projections_convert_used_to_remaining_and_redact() {
        let mut s = ProviderState::new(CatalogEntry { id: "codex".into(), name: "ChatGPT".into(), ..Default::default() }, true);
        let snap = ProviderSnapshot { primary: Some(WindowUsage { used: 0.25, resets_at: DateTime::from_timestamp(1234, 0) }), secondary: Some(WindowUsage { used: f64::NAN, resets_at: None }), primary_label: Some("private secret".into()), history_key: Some("secret".into()), ..Default::default() };
        assert!(s.apply(s.revision(), snap, Utc::now()));
        let row = project(&s);
        assert_eq!(row.primary, Some(0.75)); assert_eq!(row.primary_reset, Some(1234));
        assert_eq!(row.secondary, None); assert_eq!(row.primary_label, "사용량");
        assert!(!format!("{row:?}").contains("secret"));
        s.fail(s.revision(), "private secret".into(), false);
        assert!(project(&s).status.contains("이전"));
        s.fail(s.revision(), "private secret".into(), true);
        assert_eq!(project(&s).primary, None);
    }
    #[test]
    fn fake_source_runtime_refreshes_without_history() {
        struct Fake;
        impl UsageSource for Fake {
            fn fetch(&self, _: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
                Ok(ProviderSnapshot { primary: Some(WindowUsage { used: 0.4, resets_at: None }), history_key: Some("secret".into()), ..Default::default() })
            }
        }
        let entries = vec![CatalogEntry { id: "fake".into(), ..Default::default() }];
        let mut c = Coordinator::new_without_sampling(entries, vec![("fake".into(), sanitized(Arc::new(Fake)))], Arc::new(SystemClock::default())).unwrap();
        c.start().unwrap();
        let end = Instant::now() + Duration::from_secs(3);
        loop { let state = c.state(); if state.providers[0].primary.is_some() { assert!(state.providers[0].history_key.is_none()); assert!(state.last_sample_at.is_none()); assert!((project(&state.providers[0]).primary.unwrap()-0.6).abs()<1e-9); break; } assert!(Instant::now()<end); std::thread::sleep(Duration::from_millis(5)); }
        c.request_refresh().unwrap(); c.shutdown();
    }
}

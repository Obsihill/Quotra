//! Explicit live vs isolated synthetic provider construction.
use std::{path::PathBuf, sync::{Arc, OnceLock, atomic::{AtomicU64, Ordering}}, time::Duration};
use chrono::{DateTime, Utc};
use quotra_app_core::CatalogEntry;
use quotra_claude::{oauth::{parse_credential, Credential}, usage::{CredentialSource, UsageResponse, UsageTransport}, Error as ClaudeError};
use quotra_claude::{credential_file::{CredentialPathProvider, SystemPaths}, usage::HttpsUsageTransport};
use quotra_claude_source::{ClaudeSource, StatuslineFallbackSource};
use quotra_core::UsageHistory;
use quotra_provider_sources::{CodexAuth, CodexBackend, ProviderSource, SharedStore, SharedTransport};
use quotra_providers::{auth::{CredentialStore, WindowsVault}, codex, http::{HttpTransport, Request, Response, Transport}, ProviderError};
use quotra_runtime::{CancellationToken, Clock, Coordinator, FetchError, SystemClock, UsageSource};

pub struct SyntheticClock { seconds: AtomicU64 }
impl SyntheticClock {
    pub fn new() -> Self { Self { seconds: AtomicU64::new(0) } }
    pub fn advance(&self) { self.seconds.fetch_add(5, Ordering::AcqRel); }
    pub fn advance_by(&self, seconds: u64) { self.seconds.fetch_add(seconds, Ordering::AcqRel); }
}
impl Clock for SyntheticClock {
    fn now(&self) -> DateTime<Utc> { DateTime::from_timestamp(1_700_000_000 + self.seconds.load(Ordering::Acquire) as i64, 0).unwrap() }
    fn monotonic(&self) -> Duration { Duration::from_secs(self.seconds.load(Ordering::Acquire)) }
}

/// Deterministic, in-memory data for the visible demo. No account, credential,
/// network or filesystem access is involved; values depend only on the injected
/// synthetic clock.
#[derive(Clone, Copy)]
struct DemoProfile {
    used: f64,
    rate_per_hour: f64,
    reset_hours: i64,
    secondary_used: Option<f64>,
    secondary_rate: f64,
    secondary_reset_minutes: i64,
}

fn demo_profile(id: &str) -> DemoProfile {
    match id {
        "codex" => DemoProfile { used: 0.08, rate_per_hour: 0.018, reset_hours: 118, secondary_used: Some(0.14), secondary_rate: 0.27, secondary_reset_minutes: 250 },
        "claude" => DemoProfile { used: 0.24, rate_per_hour: 0.032, reset_hours: 94, secondary_used: Some(0.58), secondary_rate: 0.28, secondary_reset_minutes: 200 },
        "commandcode" => DemoProfile { used: 0.15, rate_per_hour: 0.024, reset_hours: 480, secondary_used: Some(0.85), secondary_rate: 0.375, secondary_reset_minutes: 120 },
        "opencode-go" => DemoProfile { used: 0.66, rate_per_hour: 0.018, reset_hours: 288, secondary_used: Some(0.95), secondary_rate: 0.375, secondary_reset_minutes: 70 },
        _ => DemoProfile { used: 0.4, rate_per_hour: 0.04, reset_hours: 100, secondary_used: None, secondary_rate: 0.0, secondary_reset_minutes: 0 },
    }
}

/// Session consumption in percentage points per hour for the visible demo.
pub fn demo_session_rate(id: &str) -> f64 { demo_profile(id).secondary_rate * 100.0 }

struct DemoSource {
    id: String,
    clock: Arc<SyntheticClock>,
    start: DateTime<Utc>,
    profile: DemoProfile,
    primary_label: String,
    secondary_label: String,
}

impl UsageSource for DemoSource {
    fn fetch(&self, _: &CancellationToken) -> Result<quotra_providers::ProviderSnapshot, FetchError> {
        let now = self.clock.now();
        let hours = (now - self.start).num_seconds() as f64 / 3600.0;
        let primary = (self.profile.used + self.profile.rate_per_hour * hours).clamp(0.0, 1.0);
        let secondary = self.profile.secondary_used.map(|used| (used + self.profile.secondary_rate * hours).clamp(0.0, 1.0));
        Ok(quotra_providers::ProviderSnapshot {
            primary: Some(quotra_providers::WindowUsage { used: primary, resets_at: Some(self.start + chrono::Duration::hours(self.profile.reset_hours)) }),
            secondary: secondary.map(|used| quotra_providers::WindowUsage { used, resets_at: Some(self.start + chrono::Duration::minutes(self.profile.secondary_reset_minutes)) }),
            plan: Some(match self.id.as_str() { "codex" => "Plus", "claude" => "Pro", "commandcode" => "Individual Pro", _ => "Go" }.into()),
            note: Some("시연용 데이터".into()),
            history_key: Some(format!("demo-{}", self.id)),
            primary_label: Some(self.primary_label.clone()),
            secondary_label: Some(self.secondary_label.clone()),
            captured_at: Some(now),
        })
    }
}

/// Build a fully synthetic coordinator with pre-seeded samples so the first
/// frame already shows a forecast. The caller drives `tick` and the fake clock.
pub fn demo_coordinator(catalog: Vec<CatalogEntry>) -> Result<(Coordinator, Arc<SyntheticClock>, Arc<UsageHistory>), String> {
    let clock = Arc::new(SyntheticClock::new());
    let now = clock.now();
    let history = Arc::new(UsageHistory::new());
    let mut sources: Vec<(String, Arc<dyn UsageSource>)> = Vec::new();
    for entry in catalog.iter().filter(|entry| entry.enabled) {
        let profile = demo_profile(&entry.id);
        let key = format!("demo-{}", entry.id);
        for (minutes, factor) in [(30_i64, 3.0), (20, 2.0), (10, 1.0)] {
            let used = (profile.used - profile.rate_per_hour * factor / 6.0).clamp(0.0, 1.0);
            history.record(&key, quotra_core::UsageWindow::Primary, used, (now - chrono::Duration::minutes(minutes)).fixed_offset());
        }
        sources.push((entry.id.clone(), Arc::new(DemoSource {
            id: entry.id.clone(),
            clock: clock.clone(),
            start: now,
            profile,
            primary_label: entry.primary_label.clone(),
            secondary_label: entry.secondary_label.clone(),
        })));
    }
    let coordinator = Coordinator::new(catalog, sources, history.clone(), clock.clone())?;
    Ok((coordinator, clock, history))
}

pub type RealCredentialMode = crate::credentials::CredentialMode<quotra_credential_store::WindowsCredentialStore, HttpTransport>;
type RuntimeParts = (Coordinator, Option<Arc<SyntheticClock>>, Arc<UsageHistory>, Option<RealCredentialMode>);
pub fn coordinator(catalog: Vec<CatalogEntry>, live: bool, smoke: bool, rust_credentials: bool, history: Arc<UsageHistory>) -> Result<RuntimeParts, String> {
    if (smoke && (live || rust_credentials)) || (rust_credentials && !live) { return Err("invalid credential mode combination".into()); }
    let mut sources: Vec<(String, Arc<dyn UsageSource>)> = Vec::new();
    let mut fake_clock = None;
    let mut credential_mode = None;
    let clock: Arc<dyn Clock>;
    if smoke {
        let synthetic = Arc::new(SyntheticClock::new());
        clock = synthetic.clone(); fake_clock = Some(synthetic);
        let http: SharedTransport = Arc::new(FakeHttp);
        let store: SharedStore = Arc::new(FakeStore);
        add_sources(&catalog, &mut sources, ProviderSource::codex_with_backend(http.clone(), codex::DEFAULT_HOST, CodexAuth::AuthFile(PathBuf::from("never-read")), Arc::new(FakeCodex)), ProviderSource::command_code(http.clone(), store.clone()), ProviderSource::opencode_go(http, store), true);
        add_claude(&catalog, &mut sources, Arc::new(ClaudeSource::with_clock(FakeClaudeCredentials, FakeClaudeTransport, || 1_700_000_000)), true);
    } else {
        clock = Arc::new(SystemClock::default());
        if live {
            let http: SharedTransport = Arc::new(HttpTransport::new().map_err(|e| if rust_credentials { "HTTPS initialization failed".to_owned() } else { e.to_string() })?);
            if rust_credentials {
                let mode = crate::credentials::CredentialMode::new_exclusive(
                    quotra_credential_store::WindowsCredentialStore,
                    HttpTransport::new().map_err(|_| "credential HTTPS initialization failed".to_owned())?,
                ).map_err(|_| "credential worker initialization failed".to_owned())?;
                if enabled(&catalog, "codex") { sources.push(("codex".into(), wrap_source("codex", Arc::new(ProviderSource::codex(http, CodexAuth::Discover))))); }
                for (id, provider) in [("commandcode", quotra_provider_settings::Provider::CommandCode), ("opencode-go", quotra_provider_settings::Provider::OpenCode)] {
                    if enabled(&catalog, id) { sources.push((id.into(), mode.source(provider))); }
                }
                credential_mode = Some(mode);
            } else {
                let store: SharedStore = Arc::new(WindowsVault);
                if enabled(&catalog, "codex") {
                    sources.push(("codex".into(), Arc::new(CodexForecastSource {
                        http: http.clone(),
                        fallback: ProviderSource::codex(http.clone(), CodexAuth::Discover),
                        app_binding: std::sync::Mutex::new((None, 0)),
                        binding: std::sync::Mutex::new((None, 0)),
                    })));
                }
                if enabled(&catalog, "commandcode") {
                    let source = ProviderSource::command_code(http.clone(), store.clone());
                    sources.push(("commandcode".into(), wrap_source("commandcode", Arc::new(source))));
                }
                if enabled(&catalog, "opencode-go") {
                    sources.push(("opencode-go".into(), Arc::new(OpenCodeForecastSource {
                        http, store, binding: std::sync::Mutex::new((None, 0)),
                    })));
                }
            }
            if enabled(&catalog, "claude") {
                sources.push(("claude".into(), Arc::new(SystemClaudeSource::default())));
            }
        }
    }
    let c = build_coordinator(catalog, sources, history.clone(), clock, smoke)?;
    Ok((c, fake_clock, history, credential_mode))
}

struct CodexForecastSource {
    http: SharedTransport,
    fallback: ProviderSource,
    app_binding: std::sync::Mutex<(Option<zeroize::Zeroizing<String>>, u64)>,
    binding: std::sync::Mutex<(Option<codex::Credential>, u64)>,
}

impl UsageSource for CodexForecastSource {
    fn fetch(&self, cancel: &CancellationToken) -> Result<quotra_providers::ProviderSnapshot, FetchError> {
        let mut binding = self.binding.lock().unwrap();
        let path = codex::auth_path().ok();
        let read = || path.as_ref().and_then(|path| codex::Credential::read(path).ok().flatten());
        if let Some(credential) = read() {
            if cancel.is_cancelled() { return Err(FetchError::Failed("Cancelled".into())); }
            let now = Utc::now();
            let result = codex::fetch_http_with_credential(self.http.as_ref(), codex::DEFAULT_HOST, &credential, now);
            if read().as_ref() != Some(&credential) {
                binding.0 = None;
                return Err(FetchError::NotConnected("Codex credential changed".into()));
            }
            if let Some(usage) = result.usage {
                if binding.0.as_ref() != Some(&credential) {
                    binding.1 = binding.1.checked_add(1)
                        .ok_or_else(|| FetchError::Failed("Codex history generation exhausted".into()))?;
                    binding.0 = Some(credential);
                }
                let mut snapshot = usage.snapshot(now, "Codex usage retrieved");
                snapshot.history_key = Some(format!("codex-local-{}", binding.1));
                return Ok(snapshot);
            }
        }
        if cancel.is_cancelled() { return Err(FetchError::Failed("Cancelled".into())); }
        let mut app_binding = self.app_binding.lock().unwrap();
        if let Some((exe, home)) = codex::find_executable().zip(path.as_ref().and_then(|p| p.parent())) {
            let now = Utc::now();
            let (result, identity) = codex::fetch_app_server_bound(&exe, home, now);
            if result.detail == "Codex account changed during quota lookup" {
                app_binding.0 = None;
                return Err(FetchError::NotConnected("Codex account changed".into()));
            }
            if let Some(usage) = result.usage {
                let mut snapshot = usage.snapshot(now, "Codex usage retrieved");
                snapshot.history_key = None;
                if let Some(identity) = identity.map(zeroize::Zeroizing::new) {
                    if app_binding.0.as_deref() != Some(&*identity) {
                        app_binding.1 = app_binding.1.checked_add(1)
                            .ok_or_else(|| FetchError::Failed("Codex history generation exhausted".into()))?;
                        app_binding.0 = Some(identity);
                    }
                    snapshot.history_key = Some(format!("codex-app-local-{}", app_binding.1));
                }
                return Ok(snapshot);
            }
        }
        if cancel.is_cancelled() { return Err(FetchError::Failed("Cancelled".into())); }
        let mut snapshot = self.fallback.fetch(cancel)?;
        snapshot.history_key = None;
        Ok(snapshot)
    }
}

struct OpenCodeForecastSource {
    http: SharedTransport,
    store: SharedStore,
    binding: std::sync::Mutex<(Option<zeroize::Zeroizing<String>>, u64)>,
}

impl UsageSource for OpenCodeForecastSource {
    fn fetch(&self, cancel: &CancellationToken) -> Result<quotra_providers::ProviderSnapshot, FetchError> {
        let mut binding = self.binding.lock().unwrap();
        let read = || self.store.load(quotra_providers::auth::OPENCODE_RESOURCE)
            .ok().flatten().map(zeroize::Zeroizing::new).filter(|key| !key.trim().is_empty());
        let Some(key) = read() else {
            binding.0 = None;
            return Err(FetchError::NotConnected("OpenCode Go credential unavailable".into()));
        };
        if binding.0.as_deref() != Some(&*key) {
            binding.1 = binding.1.checked_add(1)
                .ok_or_else(|| FetchError::Failed("OpenCode Go history generation exhausted".into()))?;
            binding.0 = Some(key.clone());
        }
        if cancel.is_cancelled() { return Err(FetchError::Failed("Cancelled".into())); }
        let result = quotra_providers::opencode::fetch_with_key(self.http.as_ref(), &key);
        if read().as_deref() != Some(&*key) {
            binding.0 = None;
            return Err(FetchError::NotConnected("OpenCode Go credential changed".into()));
        }
        let mut snapshot = result.map_err(|e| FetchError::Failed(e.0))?;
        snapshot.history_key = Some(format!("opencode-local-{}", binding.1));
        Ok(snapshot)
    }
}

pub(crate) fn build_coordinator(catalog: Vec<CatalogEntry>, sources: Vec<(String, Arc<dyn UsageSource>)>, history: Arc<UsageHistory>, clock: Arc<dyn Clock>, smoke: bool) -> Result<Coordinator, String> {
    if smoke { Coordinator::new(catalog, sources, history, clock) }
    else { Coordinator::new_without_sampling(catalog, sources, clock) }
}

fn add_sources(catalog: &[CatalogEntry], out: &mut Vec<(String, Arc<dyn UsageSource>)>, codex: ProviderSource, command: ProviderSource, opencode: ProviderSource, smoke: bool) {
    for (id, source) in [("codex", codex), ("commandcode", command), ("opencode-go", opencode)] {
        if enabled(catalog, id) {
            out.push((id.into(), if smoke { wrap_smoke_source(id, Arc::new(source)) } else { wrap_source(id, Arc::new(source)) }));
        }
    }
}
pub(crate) fn wrap_source(id: &str, source: Arc<dyn UsageSource>) -> Arc<dyn UsageSource> {
    let source: Arc<dyn UsageSource> = if matches!(id, "commandcode" | "opencode-go") {
        Arc::new(MissingKeySnapshot { inner: source })
    } else { source };
    Arc::new(DiscardHistoryKey { inner: source })
}
// Runtime state/events expose snapshot keys even when sampling is disabled.
// Remove untrusted upstream keys before publication, after sentinel detection.
struct DiscardHistoryKey { inner: Arc<dyn UsageSource> }
impl UsageSource for DiscardHistoryKey {
    fn fetch(&self, cancel: &CancellationToken) -> Result<quotra_providers::ProviderSnapshot, FetchError> {
        let mut snapshot = self.inner.fetch(cancel)?;
        snapshot.history_key = None;
        Ok(snapshot)
    }
}
// Only the isolated synthetic smoke sampler uses per-observation identities.
fn wrap_smoke_source(id: &str, source: Arc<dyn UsageSource>) -> Arc<dyn UsageSource> {
    let source: Arc<dyn UsageSource> = if matches!(id, "commandcode" | "opencode-go") {
        Arc::new(MissingKeySnapshot { inner: source })
    } else { source };
    Arc::new(IsolatedHistory { inner: source, sequence: provider_sequence(id), prefix: id.into() })
}
// Replacing a source must not restart its counter while the existing history
// remains alive. Share it across all wrappers/coordinators in this process.
fn provider_sequence(id: &str) -> Arc<AtomicU64> {
    static CLAUDE: OnceLock<Arc<AtomicU64>> = OnceLock::new();
    static CODEX: OnceLock<Arc<AtomicU64>> = OnceLock::new();
    static COMMAND: OnceLock<Arc<AtomicU64>> = OnceLock::new();
    static OPENCODE: OnceLock<Arc<AtomicU64>> = OnceLock::new();
    let slot = match id {
        "claude" => &CLAUDE, "codex" => &CODEX,
        "commandcode" => &COMMAND, "opencode-go" => &OPENCODE,
        _ => panic!("unsupported provider sequence"),
    };
    slot.get_or_init(|| Arc::new(AtomicU64::new(0))).clone()
}
fn enabled(catalog: &[CatalogEntry], id: &str) -> bool {
    catalog.iter().any(|entry| entry.enabled && entry.id.eq_ignore_ascii_case(id))
}

fn missing_key_sentinel(value: &quotra_providers::ProviderSnapshot) -> bool {
    value.primary.is_none() && value.secondary.is_none() && value.plan.is_none()
        && value.note.is_none() && value.history_key.is_none() && value.primary_label.is_none()
        && value.secondary_label.is_none() && value.captured_at.is_none()
}
struct MissingKeySnapshot { inner: Arc<dyn UsageSource> }
impl UsageSource for MissingKeySnapshot {
    fn fetch(&self, cancel: &CancellationToken) -> Result<quotra_providers::ProviderSnapshot, FetchError> {
        let value = self.inner.fetch(cancel)?;
        if missing_key_sentinel(&value) {
            Err(FetchError::NotConnected("API key not connected".into()))
        } else { Ok(value) }
    }
}

// The upstream history keys are not account-scoped. Give each successful
// observation its own in-memory series rather than joining unknown accounts.
// This intentionally sacrifices cross-refresh history/forecasting. UsageHistory
// retains empty series even after pruning, so fail closed at a finite limit.
const MAX_OBSERVATIONS: u64 = 65_536;
struct IsolatedHistory { inner: Arc<dyn UsageSource>, sequence: Arc<AtomicU64>, prefix: String }
impl UsageSource for IsolatedHistory {
    fn fetch(&self, cancel: &CancellationToken) -> Result<quotra_providers::ProviderSnapshot, FetchError> {
        if self.sequence.load(Ordering::Relaxed) >= MAX_OBSERVATIONS {
            return Err(FetchError::NotConnected("observation limit reached; restart required".into()));
        }
        let mut snapshot = self.inner.fetch(cancel)?;
        let number = self.sequence.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < MAX_OBSERVATIONS).then_some(n + 1))
            .map_err(|_| FetchError::NotConnected("observation limit reached; restart required".into()))?;
        snapshot.history_key = Some(format!("{}-observation-{number}", self.prefix));
        Ok(snapshot)
    }
}
fn add_claude(catalog: &[CatalogEntry], out: &mut Vec<(String, Arc<dyn UsageSource>)>, source: Arc<dyn UsageSource>, smoke: bool) {
    if enabled(catalog, "claude") {
        out.push(("claude".into(), if smoke { wrap_smoke_source("claude", source) } else { wrap_source("claude", source) }));
    }
}
#[derive(Default)]
struct SystemClaudeSource {
    active: std::sync::Mutex<Option<(PathBuf, StatuslineFallbackSource<HttpsUsageTransport>)>>,
}

fn register_claude(home: &std::path::Path) -> Result<quotra_statusline::Registration, quotra_statusline::Error> {
    let exe = std::env::current_exe().map_err(|_| quotra_statusline::Error::Io)?;
    let app = exe.parent().ok_or(quotra_statusline::Error::UnsafePath)?;
    quotra_statusline::bundled_bridge(home, app)?.register_if_signed_in()
}

impl UsageSource for SystemClaudeSource {
    fn fetch(&self, cancel: &CancellationToken) -> Result<quotra_providers::ProviderSnapshot, FetchError> {
        let mut active = self.active.lock().map_err(|_| FetchError::Failed("Claude source unavailable".into()))?;
        let home = SystemPaths.credential_path().ok().and_then(|path| path.parent().map(PathBuf::from));
        let Some(home) = home else {
            *active = None;
            return Err(FetchError::NotConnected("Claude Code profile unavailable".into()));
        };
        if active.as_ref().is_some_and(|(current, _)| *current != home) {
            *active = None;
            return Err(FetchError::NotConnected("Claude Code profile changed".into()));
        }
        if cancel.is_cancelled() { return Err(FetchError::Failed("Cancelled".into())); }
        // Only a missing Code login enables Desktop discovery. Never switch
        // accounts on a rejected credential, a 429 or an unsafe Code file.
        let credentials = home.join(".credentials.json");
        if std::fs::symlink_metadata(&credentials).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            *active = None;
            let result = crate::claude_desktop::fetch(cancel);
            if !std::fs::symlink_metadata(&credentials).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
                return Err(FetchError::NotConnected("Claude Code profile changed".into()));
            }
            return result;
        }
        // Discovery runs on the live worker, including after a late login.
        // A custom or unavailable status line never blocks read-only usage.
        let registration = register_claude(&home);
        if active.is_none() {
            let source = StatuslineFallbackSource::for_widget(home.clone())?;
            *active = Some((home, source));
        }
        let (_, source) = active.as_ref().unwrap();
        source.fetch(cancel).map_err(|err| {
            use quotra_statusline::Registration;
            let reason = match registration {
                Ok(Registration::NoLogin) => "Claude Code login missing",
                Ok(Registration::Custom) => "Claude custom statusline",
                Ok(Registration::Disabled) => "Claude statusline disabled",
                Err(_) => "Claude statusline setup unavailable",
                Ok(Registration::Ready) => return err,
            };
            match err {
                FetchError::NotConnected(_) => FetchError::NotConnected(reason.into()),
                FetchError::Failed(_) => FetchError::Failed(reason.into()),
            }
        })
    }
}
struct FakeClaudeCredentials;
impl CredentialSource for FakeClaudeCredentials {
    fn read_credential(&mut self) -> Result<Credential, ClaudeError> {
        parse_credential(r#"{"claudeAiOauth":{"accessToken":"synthetic-only","subscriptionType":"pro","scopes":["user:profile"]}}"#)
    }
}
struct FakeClaudeTransport;
impl UsageTransport for FakeClaudeTransport {
    fn get_usage(&mut self, _: &str, _: &str) -> Result<UsageResponse, ClaudeError> {
        Ok(UsageResponse { status: 200, body: r#"{"seven_day":{"utilization":35},"five_hour":{"utilization":20}}"#.into(), retry_after: None })
    }
}
struct FakeStore;
impl CredentialStore for FakeStore {
    fn load(&self, _: &str) -> Result<Option<String>, ProviderError> { Ok(Some("synthetic-only".into())) }
    fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> { Err(ProviderError("synthetic store is read-only".into())) }
    fn delete(&self, _: &str) -> Result<(), ProviderError> { Err(ProviderError("synthetic store is read-only".into())) }
}
struct FakeHttp;
impl Transport for FakeHttp {
    fn get(&self, r: Request<'_>) -> Result<Response, ProviderError> {
        // Pure in-memory canned protocol responses; no socket, filesystem or credential API.
        let body = if r.url.contains("opencode.ai") { r#"{"usage":{"monthly":{"percent":25}}}"# }
            else if r.url.contains("whoami") { r#"{"user":{"id":"synthetic"}}"# }
            else if r.url.contains("billing/credits") { r#"{"credits":{"monthlyCredits":15},"windowLimits":{"fiveHour":{"used":20,"cap":100}}}"# }
            else if r.url.contains("billing/subscriptions") { r#"{"planId":"individual-pro","status":"active"}"# }
            else { return Err(ProviderError("unexpected synthetic URL".into())); };
        Ok(Response { status: 200, body: body.into() })
    }
}
struct FakeCodex;
impl CodexBackend for FakeCodex {
    fn fetch(&self, _: &dyn Transport, _: &str, _: &CodexAuth, now: DateTime<Utc>) -> codex::FetchResult {
        codex::parse_raw(r#"{"used_percent":60,"window_minutes":10080,"plan_type":"plus"}"#, "synthetic", now)
    }
}

#[cfg(test)]
#[path = "claude_fallback_tests.rs"]
mod claude_fallback_tests;

#[cfg(test)]
#[path = "production_sampling_tests.rs"]
mod production_sampling_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, sync::mpsc, time::Instant};
    use quotra_runtime::{Event, StateView};

    struct Responses(VecDeque<UsageResponse>);
    impl UsageTransport for Responses {
        fn get_usage(&mut self, _: &str, _: &str) -> Result<UsageResponse, ClaudeError> {
            self.0.pop_front().ok_or(ClaudeError::Network)
        }
    }
    fn response(status: u16, body: &str) -> UsageResponse {
        UsageResponse { status, body: body.into(), retry_after: None }
    }
    struct Accounts(VecDeque<&'static str>);
    impl CredentialSource for Accounts {
        fn read_credential(&mut self) -> Result<Credential, ClaudeError> {
            let token = self.0.pop_front().ok_or(ClaudeError::NotConnected)?;
            parse_credential(&format!(r#"{{"claudeAiOauth":{{"accessToken":"{token}","subscriptionType":"pro","scopes":["user:profile"]}}}}"#))
        }
    }
    fn changed(rx: &mpsc::Receiver<Event>, predicate: impl Fn(&StateView) -> bool) -> StateView {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            if let Event::StateChanged(state) = rx.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap() {
                if predicate(&state) { return state; }
            }
        }
    }
    #[test]
    fn legacy_source_wiring_uses_only_injected_original_store() {
        use std::sync::Mutex;
        struct Record(Arc<Mutex<Vec<String>>>);
        impl CredentialStore for Record {
            fn load(&self, resource: &str) -> Result<Option<String>, ProviderError> {
                self.0.lock().unwrap().push(resource.into()); Ok(None)
            }
            fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> { panic!("legacy mode must not write") }
            fn delete(&self, _: &str) -> Result<(), ProviderError> { panic!("legacy mode must not delete") }
        }
        let reads = Arc::new(Mutex::new(Vec::new()));
        let store: SharedStore = Arc::new(Record(reads.clone()));
        let http: SharedTransport = Arc::new(FakeHttp);
        let catalog: Vec<_> = ["commandcode", "opencode-go"].into_iter().map(|id| CatalogEntry { id: id.into(), ..Default::default() }).collect();
        let mut sources = Vec::new();
        add_sources(&catalog, &mut sources,
            ProviderSource::codex_with_backend(http.clone(), codex::DEFAULT_HOST, CodexAuth::AuthFile(PathBuf::from("never-read")), Arc::new(FakeCodex)),
            ProviderSource::command_code(http.clone(), store.clone()), ProviderSource::opencode_go(http, store), false);
        let mut coordinator = Coordinator::new_without_sampling(catalog, sources, Arc::new(SystemClock::default())).unwrap();
        coordinator.tick();
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let seen = reads.lock().unwrap();
            let done = seen.iter().any(|s| s == quotra_providers::auth::COMMAND_CODE_RESOURCE)
                && seen.iter().any(|s| s == quotra_providers::auth::OPENCODE_RESOURCE);
            drop(seen);
            if done { break; }
            assert!(Instant::now() < end, "legacy fixture timed out"); std::thread::sleep(Duration::from_millis(3));
        }
        coordinator.shutdown();
        assert!(reads.lock().unwrap().iter().all(|s| s == quotra_providers::auth::COMMAND_CODE_RESOURCE || s == quotra_providers::auth::OPENCODE_RESOURCE));
    }
    #[test]
    fn missing_key_sentinel_does_not_swallow_successful_credit_note() {
        assert!(missing_key_sentinel(&quotra_providers::ProviderSnapshot::default()));
        let success = quotra_providers::ProviderSnapshot { note: Some("월간 크레딧 7 남음".into()), ..Default::default() };
        assert!(!missing_key_sentinel(&success));
    }
    #[test]
    fn modes_are_isolated_even_below_cli() {
        assert!(coordinator(crate::catalog().unwrap(), true, true, false, Arc::new(UsageHistory::new())).is_err());
        assert!(coordinator(crate::catalog().unwrap(), false, true, true, Arc::new(UsageHistory::new())).is_err());
        let (disabled, fake, _, mode) = coordinator(crate::catalog().unwrap(), false, false, false, Arc::new(UsageHistory::new())).unwrap();
        assert!(mode.is_none());
        assert!(fake.is_none());
        assert!(disabled.state().providers.iter().all(|p| !p.linked));
        let (synthetic, fake, _, mode) = coordinator(crate::catalog().unwrap(), false, true, false, Arc::new(UsageHistory::new())).unwrap();
        assert!(mode.is_none());
        assert!(fake.is_some());
        assert_eq!(synthetic.state().providers.iter().filter(|p| p.linked).count(), 4);
        let mut catalog = crate::catalog().unwrap();
        catalog.iter_mut().find(|p| p.id == "claude").unwrap().enabled = false;
        let (synthetic, _, _, _) = coordinator(catalog, false, true, false, Arc::new(UsageHistory::new())).unwrap();
        assert!(synthetic.state().providers.iter().all(|p| p.catalog.id != "claude"));
        assert_eq!(synthetic.state().providers.iter().filter(|p| p.linked).count(), 3);
    }
    #[test]
    fn claude_observations_are_isolated_and_failure_states_are_preserved() {
        let source: Arc<dyn UsageSource> = Arc::new(ClaudeSource::with_clock(
            Accounts(vec!["account-a", "account-a", "account-b", "account-b", "account-b", "account-b"].into()),
            Responses(vec![response(200, r#"{"seven_day":{"utilization":35}}"#),
                response(200, r#"{"seven_day":{"utilization":55}}"#),
                response(403, "private body"), response(401, "private body")].into()),
            || 1_700_000_000,
        ));
        let catalog = vec![CatalogEntry { id: "claude".into(), ..Default::default() }];
        let mut sources = Vec::new();
        add_claude(&catalog, &mut sources, source, true);
        let history = Arc::new(UsageHistory::new());
        let mut coordinator = Coordinator::new(catalog, sources, history.clone(), Arc::new(SystemClock::default())).unwrap();
        let rx = coordinator.subscribe();
        coordinator.start().unwrap();
        let first = changed(&rx, |s| s.providers[0].primary.as_ref().is_some_and(|v| (v.used - 0.35).abs() < 1e-9));
        let first_key = first.providers[0].history_key().to_owned();
        quotra_app_core::sample(&history, &first.providers, Utc::now());
        coordinator.request_refresh().unwrap();
        let second = changed(&rx, |s| s.providers[0].primary.as_ref().is_some_and(|v| (v.used - 0.55).abs() < 1e-9));
        let second_key = second.providers[0].history_key().to_owned();
        assert_ne!(first_key, second_key);
        quotra_app_core::sample(&history, &second.providers, Utc::now());
        let points = |key: &str| history.points(key, quotra_core::UsageWindow::Primary);
        assert_eq!(points(&first_key).len(), 1);
        assert_eq!(points(&second_key).len(), 1);
        assert!((points(&first_key)[0].used - 0.35).abs() < 1e-9);
        assert!((points(&second_key)[0].used - 0.55).abs() < 1e-9);
        coordinator.request_refresh().unwrap();
        let failed = changed(&rx, |s| s.providers[0].error.is_some());
        assert!((failed.providers[0].primary.as_ref().unwrap().used - 0.55).abs() < 1e-9);
        assert_eq!(failed.providers[0].history_key(), second_key);
        assert!(failed.providers[0].error.as_ref().unwrap().contains("403"));
        assert!(!format!("{failed:?}").contains("private body"));
        assert_eq!(crate::card_text(&failed.providers[0], true).2, "조회 오류 · 이전 값일 수 있음");
        assert!(!quotra_app_core::sample(&UsageHistory::new(), &failed.providers, Utc::now()));
        coordinator.request_refresh().unwrap();
        let disconnected = changed(&rx, |s| !s.providers[0].linked);
        assert!(disconnected.providers[0].primary.is_none());
        assert!(disconnected.providers[0].history_key.is_none());
        assert!(disconnected.providers[0].error.is_none());
        assert_eq!(crate::card_text(&disconnected.providers[0], true).2, "등록 안 됨");
        coordinator.shutdown();
    }
    #[test]
    fn detected_in_flight_account_switch_clears_old_values() {
        let source: Arc<dyn UsageSource> = Arc::new(ClaudeSource::with_clock(
            Accounts(vec!["account-a", "account-a", "account-a", "account-b"].into()),
            Responses(vec![response(200, r#"{"seven_day":{"utilization":35}}"#),
                response(200, r#"{"seven_day":{"utilization":55}}"#)].into()),
            || 1_700_000_000,
        ));
        let catalog = vec![CatalogEntry { id: "claude".into(), ..Default::default() }];
        let mut sources = Vec::new();
        add_claude(&catalog, &mut sources, source, true);
        let mut c = Coordinator::new(catalog, sources, Arc::new(UsageHistory::new()), Arc::new(SystemClock::default())).unwrap();
        let rx = c.subscribe();
        c.start().unwrap();
        changed(&rx, |s| s.providers[0].primary.is_some());
        c.request_refresh().unwrap();
        let disconnected = changed(&rx, |s| !s.providers[0].linked);
        assert!(disconnected.providers[0].primary.is_none());
        assert!(disconnected.providers[0].history_key.is_none());
        assert!(disconnected.providers[0].note.contains("account changed"));
        c.shutdown();
    }
    #[test]
    fn every_provider_isolates_observations_and_discards_untrusted_history_keys() {
        struct Synthetic;
        impl UsageSource for Synthetic {
            fn fetch(&self, _: &CancellationToken) -> Result<quotra_providers::ProviderSnapshot, FetchError> {
                Ok(quotra_providers::ProviderSnapshot {
                    history_key: Some("commandcode-monthly-0123456789ABCDEF-individual-go-synthetic-secret".into()),
                    primary: Some(quotra_providers::WindowUsage { used: 0.4, resets_at: None }),
                    ..Default::default()
                })
            }
        }
        let ids = ["commandcode", "codex", "opencode-go", "claude"];
        let catalog = ids.iter().map(|id| CatalogEntry { id: (*id).into(), ..Default::default() }).collect();
        let sources = ids.iter().map(|id| ((*id).into(), Arc::new(IsolatedHistory {
            inner: Arc::new(Synthetic), sequence: Arc::new(AtomicU64::new(0)), prefix: (*id).into()
        }) as Arc<dyn UsageSource>)).collect();
        let history = Arc::new(UsageHistory::new());
        let mut c = Coordinator::new(catalog, sources, history.clone(), Arc::new(SystemClock::default())).unwrap();
        let rx = c.subscribe();
        c.start().unwrap();
        let first = changed(&rx, |s| s.providers.iter().all(|p| p.primary.is_some()));
        assert!(quotra_app_core::sample(&history, &first.providers, Utc::now()));
        let keys: Vec<_> = first.providers.iter().map(|p| p.history_key().to_owned()).collect();
        assert!(keys.iter().all(|k| !k.contains("synthetic-secret") && k.contains("-observation-")));
        c.request_refresh().unwrap();
        let second = changed(&rx, |s| s.providers.iter().zip(&keys).all(|(p, k)| p.history_key() != k));
        for p in &second.providers {
            assert!(history.points(p.history_key(), quotra_core::UsageWindow::Primary).is_empty());
            let model = crate::forecast::production_model(p, &history, Utc::now().fixed_offset());
            assert!(matches!(model.forecast, quotra_forecast_ui::ForecastView::Unknown { .. }));
            assert_eq!(model.default_text, "예측 미지원");
        }
        c.shutdown();
    }
    #[test]
    fn malicious_command_plan_never_reaches_widget_files_or_history_key() {
        use quotra_app_services::{history::HistoryStore, settings::SettingsStore};
        const MARKER: &str = "synthetic-secret-plan-data";
        struct PlanHttp;
        impl Transport for PlanHttp {
            fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
                if request.url.contains("billing/subscriptions") {
                    return Ok(Response { status: 200, body: format!(r#"{{"planId":"individual-pro-{MARKER}","status":"active"}}"#) });
                }
                FakeHttp.get(request)
            }
        }
        let root = PathBuf::from(std::env::var_os("TMPDIR").unwrap()).join(format!("quotra-plan-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&root).unwrap();
        let settings = SettingsStore::new(root.join("settings.json"));
        let disk = HistoryStore::new(root.clone());
        let persistence = crate::persistence::Persistence::load(settings.clone(), disk.clone()).unwrap();
        let history = crate::persistence::fresh_history();
        let catalog = vec![CatalogEntry { id: "commandcode".into(), ..Default::default() }];
        let http: SharedTransport = Arc::new(PlanHttp);
        let store: SharedStore = Arc::new(FakeStore);
        let mut sources = Vec::new();
        add_sources(&catalog, &mut sources,
            ProviderSource::codex_with_backend(http.clone(), codex::DEFAULT_HOST, CodexAuth::AuthFile(PathBuf::from("never-read")), Arc::new(FakeCodex)),
            ProviderSource::command_code(http.clone(), store.clone()), ProviderSource::opencode_go(http, store), true);
        let mut c = Coordinator::new(catalog, sources, history.clone(), Arc::new(SystemClock::default())).unwrap();
        let rx = c.subscribe(); c.start().unwrap();
        let state = changed(&rx, |s| s.providers[0].primary.is_some());
        assert!(!state.providers[0].history_key().contains(MARKER));
        assert!(quotra_app_core::sample(&history, &state.providers, Utc::now()));
        c.shutdown();
        persistence.save_settings().unwrap();

        assert!(!String::from_utf8(std::fs::read(settings.path()).unwrap()).unwrap().contains(MARKER));
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn observation_limit_fails_closed_without_reusing_a_series() {
        struct Synthetic;
        impl UsageSource for Synthetic {
            fn fetch(&self, _: &CancellationToken) -> Result<quotra_providers::ProviderSnapshot, FetchError> {
                Ok(quotra_providers::ProviderSnapshot { primary: Some(quotra_providers::WindowUsage { used: 0.4, resets_at: None }), ..Default::default() })
            }
        }
        let source = Arc::new(IsolatedHistory { inner: Arc::new(Synthetic), sequence: Arc::new(AtomicU64::new(MAX_OBSERVATIONS - 1)), prefix: "commandcode".into() });
        let mut c = Coordinator::new(vec![CatalogEntry { id: "commandcode".into(), ..Default::default() }], vec![("commandcode".into(), source)], Arc::new(UsageHistory::new()), Arc::new(SystemClock::default())).unwrap();
        let rx = c.subscribe();
        c.start().unwrap();
        changed(&rx, |s| s.providers[0].primary.is_some());
        c.request_refresh().unwrap();
        let cleared = changed(&rx, |s| !s.providers[0].linked);
        assert!(cleared.providers[0].primary.is_none());
        assert!(cleared.providers[0].history_key.is_none());
        c.shutdown();
    }
}

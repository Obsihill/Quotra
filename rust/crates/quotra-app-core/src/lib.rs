//! State transitions for provider refresh and history sampling.
//! Pure application state; no network, GUI, credential or timer side effects.
use chrono::{DateTime, Utc};
use quotra_core::{UsageHistory, UsageWindow};
use quotra_providers::{ProviderSnapshot, WindowUsage};
use serde::Deserialize;

fn yes() -> bool { true }
fn default_id() -> String { "unknown".into() }
fn default_name() -> String { "Provider".into() }
fn default_primary() -> String { "주간".into() }
fn default_secondary() -> String { "세션".into() }

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CatalogEntry {
    #[serde(default = "default_id")] pub id: String,
    #[serde(default = "default_name")] pub name: String,
    pub vendor: String,
    pub plan: String,
    #[serde(default = "default_primary")] pub primary_label: String,
    #[serde(default = "default_secondary")] pub secondary_label: String,
    pub accent: String,
    pub note: String,
    #[serde(default = "yes")] pub enabled: bool,
}
impl Default for CatalogEntry {
    fn default() -> Self { Self { id: default_id(), name: default_name(), vendor: String::new(), plan: String::new(), primary_label: default_primary(), secondary_label: default_secondary(), accent: String::new(), note: String::new(), enabled: true } }
}

/// Remove C#/JSON-style comments without corrupting escaped strings or URLs.
/// Preserve newlines so JSON parser diagnostics remain meaningful.
pub fn parse_catalog(text: &str) -> Result<Vec<CatalogEntry>, serde_json::Error> {
    let mut clean = String::with_capacity(text.len());
    let mut it = text.chars().peekable();
    let (mut quoted, mut escaped) = (false, false);
    while let Some(c) = it.next() {
        if quoted {
            clean.push(c);
            if escaped { escaped = false; } else if c == '\\' { escaped = true; } else if c == '"' { quoted = false; }
        } else if c == '"' {
            quoted = true; clean.push(c);
        } else if c == '/' && it.peek() == Some(&'/') {
            it.next(); clean.push(' ');
            for next in it.by_ref() { if next == '\n' { clean.push('\n'); break; } }
        } else if c == '/' && it.peek() == Some(&'*') {
            it.next(); clean.push(' '); let mut star = false; let mut closed = false;
            for next in it.by_ref() {
                if next == '\n' { clean.push('\n'); }
                if star && next == '/' { closed = true; break; }
                star = next == '*';
            }
            if !closed { clean.push_str("/*"); }
        } else { clean.push(c); }
    }
    serde_json::from_str(&clean)
}

#[derive(Debug, Clone)]
pub struct ProviderState {
    pub catalog: CatalogEntry,
    pub primary: Option<WindowUsage>,
    pub secondary: Option<WindowUsage>,
    pub plan: String,
    pub note: String,
    pub primary_label: String,
    pub secondary_label: String,
    pub history_key: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    pub linked: bool,
    revision: u64,
}
impl ProviderState {
    pub fn new(catalog: CatalogEntry, linked: bool) -> Self {
        Self { plan: catalog.plan.clone(), note: catalog.note.clone(), primary_label: catalog.primary_label.clone(), secondary_label: catalog.secondary_label.clone(), catalog, primary: None, secondary: None, history_key: None, updated_at: None, error: None, linked, revision: 0 }
    }
    /// Capture before starting a fetch. Reject completions after credentials change.
    pub fn revision(&self) -> u64 { self.revision }
    pub fn clear_values(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.primary = None; self.secondary = None; self.updated_at = None; self.error = None;
        self.plan = self.catalog.plan.clone(); self.note = self.catalog.note.clone();
    }
    pub fn apply(&mut self, revision: u64, mut result: ProviderSnapshot, now: DateTime<Utc>) -> bool {
        if revision != self.revision { return false; }
        for usage in [&mut result.primary, &mut result.secondary].into_iter().flatten() { usage.used = usage.used.clamp(0.0, 1.0); }
        self.linked = true; self.error = None; self.updated_at = Some(result.captured_at.unwrap_or(now));
        self.primary = result.primary; self.secondary = result.secondary;
        if let Some(label) = result.primary_label { self.primary_label = label; }
        if let Some(label) = result.secondary_label { self.secondary_label = label; }
        self.plan = result.plan.filter(|v| !v.trim().is_empty()).unwrap_or_else(|| self.catalog.plan.clone());
        self.note = result.note.filter(|v| !v.trim().is_empty()).unwrap_or_else(|| self.catalog.note.clone());
        self.history_key = result.history_key;
        true
    }
    pub fn fail(&mut self, revision: u64, message: String, not_connected: bool) -> bool {
        if revision != self.revision { return false; }
        if not_connected {
            self.linked = false; self.primary = None; self.secondary = None; self.updated_at = None;
            self.history_key = None; self.plan = self.catalog.plan.clone(); self.note = message; self.error = None;
        } else { self.error = Some(message); }
        true
    }
    pub fn history_key(&self) -> &str {
        self.history_key.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&self.catalog.id)
    }
    pub fn status_text(&self) -> &'static str {
        if self.error.is_some() { "조회 오류" } else if !self.linked { "등록 안 됨" }
        else if self.primary.is_some() || self.secondary.is_some() { "연결됨" } else { "조회 중" }
    }
}

/// Record captured observations only. The caller chooses scheduling and saving.
/// Returns true when at least one provider supplied a sample, like UsageSampler.Sample.
pub fn sample(history: &UsageHistory, providers: &[ProviderState], now: DateTime<Utc>) -> bool {
    let mut recorded = false;
    for provider in providers {
        let Some(captured) = provider.updated_at.filter(|_| provider.error.is_none()) else { continue; };
        for (usage, window) in [(&provider.primary, UsageWindow::Primary), (&provider.secondary, UsageWindow::Secondary)] {
            if let Some(usage) = usage { history.record(provider.history_key(), window, usage.used, captured.fixed_offset()); recorded = true; }
        }
    }
    if recorded { history.prune(now.fixed_offset()); }
    recorded
}

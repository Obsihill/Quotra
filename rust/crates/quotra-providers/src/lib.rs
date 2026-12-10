//! Standalone, synchronous usage providers. All network transport is injectable;
//! provider functions never log credentials or HTTP response bodies on failure.
//! See README for security constraints, API and known gaps.
pub mod auth;
pub mod codex;
pub mod command_code;
pub mod http;
pub mod opencode;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowUsage { pub used: f64, pub resets_at: Option<DateTime<Utc>> }
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderSnapshot {
    pub primary: Option<WindowUsage>, pub secondary: Option<WindowUsage>,
    pub plan: Option<String>, pub note: Option<String>, pub history_key: Option<String>,
    pub primary_label: Option<String>, pub secondary_label: Option<String>, pub captured_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderError(pub String);
impl std::fmt::Display for ProviderError { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) } }
impl std::error::Error for ProviderError {}

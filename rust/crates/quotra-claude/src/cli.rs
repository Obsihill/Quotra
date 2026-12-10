//! Offline parsing and safety predicates only. No Claude executable is launched.
use crate::{usage::{Snapshot, Window}, Error};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::Value;
use std::{collections::{BTreeMap, HashSet}, path::{Component, Path}, sync::OnceLock};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthStatus {
    pub logged_in: bool, pub subscription_type: Option<String>, pub account_uuid: Option<String>,
    pub organization_uuid: Option<String>, pub email: Option<String>, pub config_directory: Option<String>,
}
impl AuthStatus {
    pub fn is_subscription_login(&self) -> bool { self.logged_in && self.subscription_type.is_some() }
    pub fn has_stable_identity(&self) -> bool { self.account_uuid.is_some() || (self.organization_uuid.is_some() && self.email.is_some()) }
    pub fn same_stable_identity(&self, other: &Self) -> bool {
        fn eq(a: &Option<String>, b: &Option<String>) -> bool { match (a, b) { (None, None) => true, (Some(a), Some(b)) => a.eq_ignore_ascii_case(b), _ => false } }
        self.has_stable_identity() && other.has_stable_identity() && eq(&self.account_uuid, &other.account_uuid) && eq(&self.organization_uuid, &other.organization_uuid) && eq(&self.email, &other.email)
    }
}
fn read_string(v: &Value, key: &str) -> Result<Option<String>, Error> {
    match v.get(key) { None | Some(Value::Null) => Ok(None), Some(Value::String(s)) => Ok((!s.trim().is_empty()).then(|| s.trim().to_owned())), _ => Err(Error::CliInvalid) }
}
fn uuid_alias(v: &Value, keys: &[&str]) -> Result<Option<String>, Error> {
    let mut result: Option<String> = None;
    for key in keys {
        if let Some(value) = v.get(*key).filter(|v| !v.is_null()) {
            let parsed = value.as_str().and_then(|s| Uuid::parse_str(s).ok()).ok_or(Error::CliInvalid)?.to_string();
            if result.as_ref().is_some_and(|old| old != &parsed) { return Err(Error::CliInvalid); }
            result = Some(parsed);
        }
    }
    Ok(result)
}
fn lexical_absolute(path: &str) -> Option<String> {
    let path = Path::new(path);
    let absolute = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().ok()?.join(path) };
    let mut out = std::path::PathBuf::new();
    for part in absolute.components() {
        match part { Component::CurDir => (), Component::ParentDir => { if !out.pop() { return None; } }, other => out.push(other.as_os_str()) }
    }
    Some(out.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_ascii_lowercase())
}
pub fn parse_auth_status(json: &str, expected_home: &str) -> Result<AuthStatus, Error> {
    if json.len() > 32 * 1024 { return Err(Error::CliInvalid); }
    let root: Value = serde_json::from_str(json).map_err(|_| Error::CliInvalid)?;
    let logged_in = root.get("loggedIn").and_then(Value::as_bool).ok_or(Error::CliInvalid)?;
    if !logged_in { return Ok(AuthStatus { logged_in, subscription_type: None, account_uuid: None, organization_uuid: None, email: None, config_directory: None }); }
    let method = read_string(&root, "authMethod")?;
    let subscription = read_string(&root, "subscriptionType")?;
    let provider = read_string(&root, "apiProvider")?;
    let config = read_string(&root, "configDirectory")?;
    if let Some(dir) = &config {
        if lexical_absolute(dir).is_none() || lexical_absolute(dir) != lexical_absolute(expected_home) { return Err(Error::CliInvalid); }
    }
    let account = uuid_alias(&root, &["accountUuid", "account_uuid", "userUuid", "user_uuid"])?;
    let org = uuid_alias(&root, &["organizationUuid", "organization_uuid", "orgId", "orgUuid"])?;
    let email = read_string(&root, "email")?;
    if email.as_ref().is_some_and(|s| s.len() > 254 || s.chars().any(char::is_control) || !s.contains('@')) { return Err(Error::CliInvalid); }
    let m = method.as_deref().unwrap_or("").to_ascii_lowercase();
    let s = subscription.as_deref().unwrap_or("").to_ascii_lowercase();
    let first_party = provider.as_deref().map_or(true, |p| p.eq_ignore_ascii_case("firstParty") || p.eq_ignore_ascii_case("claude.ai"));
    let eligible = first_party && matches!(m.as_str(), "claude.ai" | "oauth_token") && matches!(s.as_str(), "free" | "pro" | "max" | "team" | "enterprise");
    Ok(AuthStatus { logged_in, subscription_type: eligible.then_some(s), account_uuid: if eligible { account } else { None }, organization_uuid: if eligible { org } else { None }, email: if eligible { email } else { None }, config_directory: config })
}
/// Sanitize inherited environment before invoking any future CLI implementation.
pub fn probe_environment<I, K, V>(input: I, home: &str) -> BTreeMap<String, String>
where I: IntoIterator<Item = (K, V)>, K: Into<String>, V: Into<String> {
    let mut result = BTreeMap::new();
    for (key, value) in input { let key = key.into(); let upper = key.to_ascii_uppercase();
        if key.starts_with('=') || upper.starts_with("ANTHROPIC_") || upper.starts_with("CLAUDE_CODE_") || upper.starts_with("CLAUDE_REMOTE_CONTROL_") || matches!(upper.as_str(), "CLAUDE_CONFIG_DIR" | "DISABLE_AUTOUPDATER" | "NODE_OPTIONS" | "NODE_PATH") { continue; }
        result.insert(key, value.into());
    }
    for (k, v) in [("CLAUDE_CONFIG_DIR",home), ("CLAUDE_CODE_SKIP_PROMPT_HISTORY","1"), ("CLAUDE_CODE_SAFE_MODE","1"), ("DISABLE_AUTOUPDATER","1")] { result.insert(k.to_owned(), v.to_owned()); }
    result
}
pub fn contains_unattended_dialog(screen: &str) -> bool {
    let lower = screen.to_lowercase();
    ["do you trust", "trust this folder", "trust the files", "press enter to continue", "sign in", "log in", "login required", "consent", "accept the terms", "terms of service", "policy approval", "managed policy", "allow access", "approve access", "permission required", "authentication required", "choose an account", "select an organization"].iter().any(|s| lower.contains(s))
}
pub fn is_ready_prompt_capture(screen: &str, cursor_row: usize) -> bool {
    let lines: Vec<_> = screen.split('\n').collect();
    if !lines.get(cursor_row).is_some_and(|s| matches!(s.trim(), "❯" | ">")) { return false; }
    for line in lines.iter().skip(cursor_row + 1) {
        let text = normalize(line);
        if text.is_empty() || text.chars().all(|c| c == ' ' || ('\u{2500}'..='\u{257f}').contains(&c)) { continue; }
        return text.to_lowercase().starts_with("? for shortcuts");
    }
    false
}
fn normalize(s: &str) -> String { s.split_whitespace().collect::<Vec<_>>().join(" ") }
fn strip_ansi(input: &str) -> Option<String> {
    let mut chars = input.chars().peekable(); let mut out = String::new();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.next()? {
                '[' => { let mut done = false; for c in chars.by_ref() { if ('@'..='~').contains(&c) { done = true; break; } } if !done { return None; } },
                ']' => { let mut done = false; while let Some(c) = chars.next() { if c == '\x07' { done = true; break; } if c == '\x1b' && chars.peek() == Some(&'\\') { chars.next(); done = true; break; } } if !done { return None; } },
                _ => ()
            }
        } else if c == '\r' { out.push('\n'); if chars.peek() == Some(&'\n') { chars.next(); } }
        else if c == '\n' || c == '\t' || c >= ' ' { out.push(c); }
    }
    Some(out)
}
fn regexes() -> &'static (Regex, Regex) {
    static REGEXES: OnceLock<(Regex, Regex)> = OnceLock::new();
    REGEXES.get_or_init(|| (Regex::new(r"(?i)(\d{1,3}(?:\.\d{1,2})?)\s*%\s*(used|remaining)\b").unwrap(),
        Regex::new(r"\b\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:\d{2})\b").unwrap()))
}
fn session_header(s: &str) -> bool { s.eq_ignore_ascii_case("Current session") }
fn weekly_header(s: &str) -> bool { s.eq_ignore_ascii_case("Current week (all models)") }
fn any_header(s: &str) -> bool {
    let s = s.to_lowercase(); session_header(&s) || ["current week", "current month", "weekly limits", "extra usage", "usage credits", "usage insights", "what's contributing", "what’s contributing", "usage by model"].iter().any(|p| s.starts_with(p)) || s == "insights"
}
fn section(lines: &[String], start: usize) -> Option<Window> {
    let (percent_re, date_re) = regexes(); let mut values = Vec::new(); let mut dates = HashSet::new();
    for line in lines.iter().skip(start+1).take(18) {
        if any_header(line) { break; }
        let mut matched = 0;
        for cap in percent_re.captures_iter(line) {
            let m = cap.get(0)?;
            if m.start() > 0 && line[..m.start()].chars().next_back().is_some_and(|c| c.is_ascii_digit() || matches!(c, '.' | '+' | '-')) { continue; }
            let value: f64 = cap.get(1)?.as_str().parse().ok()?;
            if !(0.0..=100.0).contains(&value) { return None; }
            values.push(if cap.get(2)?.as_str().eq_ignore_ascii_case("remaining") { 100.0-value } else { value }); matched += 1;
        }
        if line.matches('%').count() != matched { return None; }
        for m in date_re.find_iter(line) { if let Ok(t) = DateTime::parse_from_rfc3339(m.as_str()) { dates.insert(t.with_timezone(&Utc)); } }
    }
    if values.len() != 1 { return None; }
    Some(Window { used: values[0] / 100.0, resets_at: if dates.len() == 1 { dates.into_iter().next() } else { None } })
}
pub fn parse_usage_capture(capture: &str, captured_at: DateTime<Utc>) -> Option<Snapshot> {
    if capture.len() > 128 * 1024 { return None; }
    let stripped = strip_ansi(capture)?;
    let lines: Vec<String> = stripped.split('\n').map(normalize).collect();
    let sessions: Vec<_> = lines.iter().enumerate().filter(|(_, s)| session_header(s)).map(|(i,_)| i).collect();
    let weeks: Vec<_> = lines.iter().enumerate().filter(|(_, s)| weekly_header(s)).map(|(i,_)| i).collect();
    if sessions.len()!=1 || weeks.len()!=1 || sessions[0]>=weeks[0] { return None; }
    Some(Snapshot { primary: section(&lines, weeks[0])?, secondary: Some(section(&lines, sessions[0])?), plan: Some("Claude Code 구독".into()),
        primary_label: "주간", secondary_label: "5시간", history_key: "claude-cli".into(), captured_at: Some(captured_at), note: Some("Claude Code CLI /usage에서 조회".into()) })
}

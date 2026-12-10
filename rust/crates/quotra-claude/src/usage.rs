use crate::Error;
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use serde_json::Value;
use std::{path::Path, time::UNIX_EPOCH};

mod https;
pub use https::HttpsUsageTransport;

pub const USAGE_ENDPOINT: &str = "https://api.anthropic.com/api/oauth/usage";
pub const PROFILE_ENDPOINT: &str = "https://api.anthropic.com/api/oauth/profile";
pub const ANTHROPIC_BETA: &str = "oauth-2025-04-20";

#[derive(Debug, Clone, PartialEq)]
pub struct Window { pub used: f64, pub resets_at: Option<DateTime<Utc>> }
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub primary: Window,
    pub secondary: Option<Window>,
    pub plan: Option<String>,
    pub primary_label: &'static str,
    pub secondary_label: &'static str,
    pub history_key: String,
    pub captured_at: Option<DateTime<Utc>>,
    pub note: Option<String>,
}
fn parse_reset(value: &str) -> Option<DateTime<Utc>> {
    let text = value.trim();
    if let Ok(date) = DateTime::parse_from_rfc3339(text) { return Some(date.with_timezone(&Utc)); }
    // DateTimeOffset.TryParse(..., AssumeUniversal) also accepts zone-free ISO dates.
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"] {
        if let Ok(date) = NaiveDateTime::parse_from_str(text, format) { return Some(date.and_utc()); }
    }
    NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?.and_hms_opt(0, 0, 0).map(|date| date.and_utc())
}
fn read_window(root: &Value, name: &str) -> Result<Option<Window>, Error> {
    let Some(window) = root.get(name).filter(|v| !v.is_null()) else { return Ok(None) };
    let percent = window.as_object().and_then(|v| v.get("utilization")).and_then(Value::as_f64)
        .filter(|x| x.is_finite() && *x >= 0.0).ok_or(Error::InvalidResponse)?;
    let resets_at = window.get("resets_at").and_then(Value::as_str).and_then(parse_reset);
    Ok(Some(Window { used: (percent / 100.0).clamp(0.0, 1.0), resets_at }))
}
// last_field is used only after the complete original or rewritten document
// has passed Value validation. The lower-level slice helpers also locate retry
// candidates in unvalidated input; the retry never trusts them as validation.
// RawValue is avoided because it reserves some otherwise legal object keys.
// Keys are decoded by serde_json for escaped-name and last-property semantics.
fn skip_space(bytes: &[u8], mut pos: usize) -> usize {
    while matches!(bytes.get(pos), Some(b' ' | b'\n' | b'\r' | b'\t')) { pos += 1; }
    pos
}
fn string_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'"') { return None; }
    let mut pos = start + 1;
    while let Some(&byte) = bytes.get(pos) {
        match byte {
            b'"' => return Some(pos + 1),
            b'\\' => { pos = pos.checked_add(2)?; }
            _ => pos += 1,
        }
    }
    None
}
fn value_end(bytes: &[u8], start: usize) -> Option<usize> {
    match *bytes.get(start)? {
        b'"' => string_end(bytes, start),
        b'{' | b'[' => {
            // Iterative, constant-stack traversal. Used for last_field after
            // the full decode enforces nesting and syntax rules.
            let mut depth = 0usize;
            let mut pos = start;
            while let Some(&byte) = bytes.get(pos) {
                match byte {
                    b'"' => { pos = string_end(bytes, pos)?; continue; }
                    b'{' | b'[' => depth = depth.checked_add(1)?,
                    b'}' | b']' => {
                        depth = depth.checked_sub(1)?;
                        if depth == 0 { return Some(pos + 1); }
                    }
                    _ => {}
                }
                pos += 1;
            }
            None
        }
        _ => {
            let mut pos = start;
            while let Some(&byte) = bytes.get(pos) {
                if matches!(byte, b' ' | b'\n' | b'\r' | b'\t' | b',' | b'}' | b']') { break; }
                pos += 1;
            }
            (pos > start).then_some(pos)
        }
    }
}
fn last_field<'a>(input: &'a str, wanted: &str) -> Option<&'a str> {
    let bytes = input.as_bytes();
    let mut pos = skip_space(bytes, 0);
    if bytes.get(pos) != Some(&b'{') { return None; }
    pos += 1;
    let mut selected = None;
    loop {
        pos = skip_space(bytes, pos);
        if bytes.get(pos) == Some(&b'}') { return selected; }
        let key_end = string_end(bytes, pos)?;
        let key: String = serde_json::from_str(input.get(pos..key_end)?).ok()?;
        pos = skip_space(bytes, key_end);
        if bytes.get(pos) != Some(&b':') { return None; }
        let start = skip_space(bytes, pos + 1);
        pos = value_end(bytes, start)?;
        if key == wanted { selected = input.get(start..pos); }
        pos = skip_space(bytes, pos);
        match bytes.get(pos) {
            Some(b',') => pos += 1,
            Some(b'}') => return selected,
            _ => return None,
        }
    }
}

// First decode normally so all JSON, including overwritten values, is validated.
// Selected object tokens are invalid utilization values even if Value has
// coerced a serde-private-looking object into a number. Recover the original
// number text only afterward for correctly rounded JsonElement-compatible f64s.
fn restore_percentage_precision(input: &str, root: &mut Value) -> Result<(), Error> {
    for name in ["seven_day", "five_hour"] {
        let Some(text) = last_field(input, name).and_then(|window| last_field(window, "utilization")) else { continue };
        if text.starts_with('{') { return Err(Error::InvalidResponse); }
        if !matches!(text.as_bytes().first(), Some(b'-' | b'0'..=b'9')) { continue; }
        let Ok(percent) = text.parse::<f64>() else { continue };
        let Some(number) = serde_json::Number::from_f64(percent) else { continue };
        if let Some(usage) = root.get_mut(name).and_then(Value::as_object_mut).and_then(|obj| obj.get_mut("utilization")) {
            let Some(previous) = usage.as_f64() else { continue };
            // A rounded negative subnormal must be rejected even if serde's
            // default decoder rounded it to signed zero. Keep all other prior
            // validity decisions (including non-finite and decoded Value APIs).
            if previous == 0.0 && percent.is_subnormal() && percent < 0.0 {
                return Err(Error::InvalidResponse);
            }
            if (previous.is_finite() && previous >= 0.0) != (percent >= 0.0) { continue; }
            *usage = Value::Number(number);
        }
    }
    Ok(())
}
// First try the normal Value decoder. On failure, a fallback can replace only
// complete, syntactically valid number tokens rejected by the Value decoder
// with 0 and ask the same decoder to validate the *entire*
// resulting document. Strings, nesting, duplicate keys and all non-numeric
// bytes are left intact; serde_json's recursion limit still applies. A selected
// number rejected by Value is restored only when its correctly rounded f64 is
// finite and nonnegative. Private-looking objects remain subject to serde's
// existing Value-specific interpretation after the numeric replacement.
// The retry costs one input-sized allocation, scanning and number conversions;
// no input bound is imposed here (the HTTPS adapter limits bodies to 1 MiB).
fn neutralize_decoder_rejected_numbers(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut output = None::<String>;
    let mut copied = 0;
    let mut pos = 0;
    let mut previous = None;
    while pos < bytes.len() {
        let byte = bytes[pos];
        if byte == b'"' {
            pos = string_end(bytes, pos)?;
            previous = Some(b'"');
            continue;
        }
        if matches!(byte, b'-' | b'0'..=b'9')
            && matches!(previous, None | Some(b':' | b',' | b'['))
        {
            let end = value_end(bytes, pos)?;
            let token = input.get(pos..end)?;
            // IgnoredAny validates a standalone number's full JSON grammar but
            // doesn't convert it to f64; the final Value decode validates all
            // surrounding syntax and strings (IgnoredAny alone cannot do that).
            if serde_json::from_str::<serde::de::IgnoredAny>(token).is_ok()
                && token.parse::<f64>().is_ok()
                && serde_json::from_str::<Value>(token).is_err()
            {
                let out = output.get_or_insert_with(|| String::with_capacity(input.len()));
                out.push_str(input.get(copied..pos)?);
                out.push('0');
                copied = end;
                pos = end;
                previous = Some(b'0');
                continue;
            }
        }
        if !matches!(byte, b' ' | b'\n' | b'\r' | b'\t') { previous = Some(byte); }
        pos += 1;
    }
    let mut output = output?;
    output.push_str(input.get(copied..)?);
    Some(output)
}

pub fn parse_usage(input: &str, plan: Option<&str>) -> Result<Snapshot, Error> {
    let mut root: Value = match serde_json::from_str(input) {
        Ok(root) => root,
        Err(_) => {
            let rewritten = neutralize_decoder_rejected_numbers(input).ok_or(Error::InvalidResponse)?;
            let root = serde_json::from_str(&rewritten).map_err(|_| Error::InvalidResponse)?;
            for name in ["seven_day", "five_hour"] {
                if let Some(text) = last_field(input, name).and_then(|window| last_field(window, "utilization")) {
                    // A rejected negative token was neutralized to zero; don't
                    // let that replacement turn invalid usage into valid usage.
                    // Accepted tokens keep the existing precision/sign checks.
                    if text.parse::<f64>().is_ok_and(|number| !number.is_finite()
                        || (number < 0.0 && serde_json::from_str::<Value>(text).is_err())) {
                        return Err(Error::InvalidResponse);
                    }
                }
            }
            root
        }
    };
    restore_percentage_precision(input, &mut root)?;
    parse_usage_value(&root, plan)
}
pub fn parse_usage_value(root: &Value, plan: Option<&str>) -> Result<Snapshot, Error> {
    if !root.is_object() { return Err(Error::InvalidResponse); }
    let weekly = read_window(root, "seven_day")?;
    let session = read_window(root, "five_hour")?;
    let weekly_present = weekly.is_some();
    let primary = weekly.or_else(|| session.clone()).ok_or(Error::InvalidResponse)?;
    Ok(Snapshot { primary, secondary: if weekly_present { session } else { None }, plan: plan.map(str::to_owned),
        primary_label: if weekly_present { "주간" } else { "5시간" }, secondary_label: "5시간",
        history_key: if weekly_present { "claude" } else { "claude-five-hour" }.to_string(), captured_at: None, note: None })
}
pub fn plan_label(plan: Option<&str>) -> Option<&'static str> {
    match plan?.to_ascii_lowercase().as_str() { "pro" => Some("Claude Pro"), "max" => Some("Claude Max"), "free" => Some("Claude Free"), _ => None }
}
/// Retry-After accepts integer seconds or an HTTP date; values clamp to 60s..24h.
pub fn retry_at(now: i64, header: Option<&str>, default_seconds: i64) -> i64 {
    let delay = header.and_then(|v| v.trim().parse::<i64>().ok().or_else(|| {
        let date = httpdate::parse_http_date(v).ok()?;
        let epoch_seconds = date.duration_since(UNIX_EPOCH).ok()?.as_secs();
        i64::try_from(epoch_seconds).ok().map(|s| s.saturating_sub(now))
    })).unwrap_or(default_seconds).clamp(60, 86_400);
    now.saturating_add(delay)
}
#[derive(Default, Debug)]
pub struct UsageBackoff { retry_at: i64 }
impl UsageBackoff {
    pub fn check(&self, now: i64) -> Result<(), Error> {
        if now < self.retry_at { Err(Error::RateLimited { retry_at: self.retry_at }) } else { Ok(()) }
    }
    pub fn record_429(&mut self, now: i64, retry_after: Option<&str>) -> Error {
        self.retry_at = retry_at(now, retry_after, 120);
        Error::RateLimited { retry_at: self.retry_at }
    }
}
pub fn classify_usage_http(status: u16, now: i64, retry_after: Option<&str>, backoff: &mut UsageBackoff) -> Result<(), Error> {
    match status { 200..=299 => Ok(()), 401 => Err(Error::NotConnected), 403 => Err(Error::Forbidden),
        429 => Err(backoff.record_429(now, retry_after)), _ => Err(Error::Http(status)) }
}
/// True only for the first 401 when a refresh has not already occurred and is allowed.
pub fn should_refresh_after_usage(status: u16, already_refreshed: bool, allow_refresh: bool) -> bool {
    status == 401 && !already_refreshed && allow_refresh
}
/// Only allows the original endpoint, or HTTP(S) loopback with a different existing test file.
/// Canonical paths and file IDs reject links and hard links to the default. This
/// check alone does not prevent TOCTOU replacement: a future diagnostic adapter
/// must bind validation and credential reading to securely opened handles. The
/// crate's fetch_read_only deliberately does not enable diagnostic endpoints.
pub fn validate_diagnostic(endpoint: &str, explicit_file: Option<&Path>, default_file: &Path) -> Result<(), Error> {
    if endpoint == USAGE_ENDPOINT { return Ok(()); }
    let url = url::Url::parse(endpoint).map_err(|_| Error::UnsafeDiagnostic)?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() { return Err(Error::UnsafeDiagnostic); }
    let loopback = match url.host() { Some(url::Host::Ipv4(a)) => a.is_loopback(), Some(url::Host::Ipv6(a)) => a.is_loopback(),
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"), None => false };
    if !loopback { return Err(Error::UnsafeDiagnostic); }
    let test = std::fs::canonicalize(explicit_file.ok_or(Error::UnsafeDiagnostic)?).map_err(|_| Error::UnsafeDiagnostic)?;
    let default = std::fs::canonicalize(default_file).map_err(|_| Error::UnsafeDiagnostic)?;
    let same = if cfg!(windows) { test.to_string_lossy().eq_ignore_ascii_case(&default.to_string_lossy()) } else { test == default };
    if same || same_file::is_same_file(&test, &default).map_err(|_| Error::UnsafeDiagnostic)? { return Err(Error::UnsafeDiagnostic); }
    Ok(())
}
/// Response from a caller-supplied HTTP adapter. It may contain private data; do not log it.
pub struct UsageResponse { pub status: u16, pub retry_after: Option<String>, pub body: String }
/// Implementations must disable redirects and automatic cookies, enforce a 10s
/// timeout, send Accept: application/json and the ANTHROPIC_BETA header, and
/// never log the token or body. `HttpsUsageTransport` provides this policy.
pub trait UsageTransport {
    fn get_usage(&mut self, endpoint: &str, bearer: &str) -> Result<UsageResponse, Error>;
}
/// Complete, read-only OAuth usage query using an injected transport. Only the
/// fixed production endpoint is accepted because this function receives an
/// already-parsed credential and cannot prove it came from a diagnostic file.
/// It never refreshes, writes files, retries 401, or discovers fallback sources.
pub fn fetch_read_only<T: UsageTransport>(transport: &mut T, credential: &crate::oauth::Credential,
    endpoint: &str, now_seconds: i64, backoff: &mut UsageBackoff) -> Result<Snapshot, Error> {
    if endpoint != USAGE_ENDPOINT { return Err(Error::UnsafeDiagnostic); }
    backoff.check(now_seconds)?;
    credential.check(now_seconds.saturating_mul(1000), None, false)?;
    if !credential.has_usage_scope { return Err(Error::MissingProfileScope); }
    let response = transport.get_usage(endpoint, credential.access_token())?;
    classify_usage_http(response.status, now_seconds, response.retry_after.as_deref(), backoff)?;
    let mut snapshot = parse_usage(&response.body, plan_label(credential.plan.as_deref()))?;
    snapshot.note = Some("Claude Code 로그인으로 조회".to_string());
    Ok(snapshot)
}

/// Supplies the current credential without modifying it. Implementations are
/// responsible for safe, consistent reads and must never log credential data.
pub trait CredentialSource {
    fn read_credential(&mut self) -> Result<crate::oauth::Credential, Error>;
}

/// Like `fetch_read_only`, but rereads an injected source before returning usage
/// and rejects a changed credential. FileCredentialSource also binds and checks
/// the selected path, file identity and complete content. Other sources must
/// consistently identify the account. Callers must handle races after return.
/// This query itself performs no writes, refresh, retries or fallback.
pub fn fetch_read_only_checked<S: CredentialSource, T: UsageTransport>(source: &mut S,
    transport: &mut T, endpoint: &str, now_seconds: i64,
    backoff: &mut UsageBackoff) -> Result<Snapshot, Error> {
    if endpoint != USAGE_ENDPOINT { return Err(Error::UnsafeDiagnostic); }
    backoff.check(now_seconds)?;
    let before = source.read_credential()?;
    let snapshot = fetch_read_only(transport, &before, endpoint, now_seconds, backoff)?;
    let after = source.read_credential().map_err(|_| Error::AccountChanged)?;
    if !before.same_file_origin(&after) || before.fingerprint() != after.fingerprint() || before.has_usage_scope != after.has_usage_scope
        || before.plan != after.plan { return Err(Error::AccountChanged); }
    Ok(snapshot)
}

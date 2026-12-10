//! Pure statusline transformations. Storage/atomic publication is the caller's job.
use crate::{fingerprint, usage::{parse_usage_value, Snapshot}, Error};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Map, Value};

/// Render the model name and rate limits printed by the native statusline
/// collector. The input may contain private data and must never be logged.
pub fn display_line(input: &str) -> Result<String, Error> {
    let root: Value = serde_json::from_str(input).map_err(|_| Error::InvalidResponse)?;
    let mut parts = Vec::new();
    if let Some(name) = root.get("model").and_then(|v| v.get("display_name")).and_then(Value::as_str) {
        parts.push(name.to_owned());
    }
    if let Some(limits) = root.get("rate_limits") {
        for (key, label) in [("five_hour", "5h"), ("seven_day", "7d")] {
            if let Some(percent) = limits.get(key).and_then(|w| w.get("used_percentage")).and_then(Value::as_f64) {
                let mut text = format!("{percent:.1}");
                if text.ends_with(".0") { text.truncate(text.len() - 2); }
                parts.push(format!("{label}: {text}%"));
            }
        }
    }
    Ok(parts.join(" | "))
}
/// Validate a session ID before using it in a filename.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 100 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
/// Creates a sample with quota fields only. A preexisting session binding must
/// match; never rebind a session after the credentials change. Publication must
/// additionally check credentials again immediately before its atomic rename.
pub fn collect_sample(input: &str, credential_bytes: &[u8], session_binding: Option<&str>, now: DateTime<Utc>) -> Result<(String, Value), Error> {
    let root: Value = serde_json::from_str(input).map_err(|_| Error::InvalidResponse)?;
    let id = root.get("session_id").and_then(Value::as_str).filter(|id| valid_session_id(id)).ok_or(Error::InvalidResponse)?;
    let fp = fingerprint(credential_bytes);
    if session_binding.is_some_and(|binding| binding != fp) { return Err(Error::AccountChanged); }
    let mut sample = Map::new();
    sample.insert("captured_at".into(), json!(now.to_rfc3339()));
    sample.insert("credential_fingerprint".into(), json!(fp));
    if let Some(limits) = root.get("rate_limits").and_then(Value::as_object) {
        for name in ["five_hour", "seven_day"] {
            if let Some(w) = limits.get(name).and_then(Value::as_object) {
                if let (Some(used), Some(resets)) = (w.get("used_percentage").filter(|v| v.is_number()), w.get("resets_at").filter(|v| v.is_number())) {
                    sample.insert(name.into(), json!({"used_percentage":used, "resets_at":resets}));
                }
            }
        }
    }
    Ok((id.to_owned(), Value::Object(sample)))
}
/// Reject stale, future, mismatched, oversized, malformed or expired samples.
/// Caller should fingerprint the credentials again after reading this snapshot.
pub fn read_sample(input: &str, credential_bytes: &[u8], now: DateTime<Utc>) -> Option<Snapshot> {
    if input.len() > 16_384 { return None; }
    let root: Value = serde_json::from_str(input).ok()?;
    let fp = fingerprint(credential_bytes);
    if root.get("credential_fingerprint")?.as_str()? != fp { return None; }
    let captured = DateTime::parse_from_rfc3339(root.get("captured_at")?.as_str()?).ok()?.with_timezone(&Utc);
    if captured > now + chrono::Duration::seconds(5) || now.signed_duration_since(captured) > chrono::Duration::minutes(2) { return None; }
    let mut normalized = Map::new();
    for name in ["five_hour", "seven_day"] {
        let Some(window) = root.get(name).and_then(Value::as_object) else { continue };
        let Some(percent) = window.get("used_percentage").and_then(Value::as_f64).filter(|x| x.is_finite() && (0.0..=100.0).contains(x)) else { continue };
        let Some(seconds) = window.get("resets_at").and_then(Value::as_i64).filter(|s| *s > 0 && *s <= 253_402_300_799) else { continue };
        let Some(reset) = Utc.timestamp_opt(seconds, 0).single().filter(|t| *t > now) else { continue };
        normalized.insert(name.into(), json!({"utilization":percent,"resets_at":reset.to_rfc3339()}));
    }
    if normalized.is_empty() { return None; }
    let weekly = normalized.contains_key("seven_day");
    let mut snapshot = parse_usage_value(&Value::Object(normalized), None).ok()?;
    snapshot.captured_at = Some(captured);
    snapshot.history_key = format!("claude-statusline-{}-{}", &fp[..16], if weekly { "weekly" } else { "five-hour" });
    snapshot.note = Some("Claude 상태줄에서 받은 한도".to_string());
    Some(snapshot)
}
/// Transforms settings only; caller must implement ACL-preserving atomic save,
/// concurrent-change detection and reparse-point checks before writing.
pub fn install_settings(settings: &Value, managed_command: &str) -> Result<Value, Error> {
    let mut result = settings.clone();
    let obj = result.as_object_mut().ok_or(Error::InvalidResponse)?;
    if let Some(existing) = obj.get("statusLine").filter(|v| !v.is_null()) {
        if existing.get("command").and_then(Value::as_str) != Some(managed_command) { return Err(Error::InvalidResponse); }
        return Ok(result);
    }
    obj.insert("statusLine".into(), json!({"type":"command","command":managed_command}));
    Ok(result)
}
pub fn remove_settings(settings: &Value, managed_command: &str) -> Result<Value, Error> {
    let mut result = settings.clone();
    let obj = result.as_object_mut().ok_or(Error::InvalidResponse)?;
    if obj.get("statusLine").and_then(|v| v.get("command")).and_then(Value::as_str) == Some(managed_command) { obj.remove("statusLine"); }
    Ok(result)
}

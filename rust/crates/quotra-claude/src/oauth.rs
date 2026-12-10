use crate::{fingerprint, Error};
use serde_json::{json, Map, Value};
use std::{collections::HashMap, fmt, path::PathBuf, sync::Arc};

pub const TOKEN_ENDPOINT: &str = "https://platform.claude.com/v1/oauth/token";
pub const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const MAX_UNIX_MILLIS: i64 = 253_402_300_799_999;

/// Holds secrets. Debug is redacted; callers must not log getters or serialized JSON.
#[derive(Clone)]
pub struct Credential {
    access_token: String,
    refresh_token: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub plan: Option<String>,
    pub has_usage_scope: bool,
    fingerprint: String,
    file_origin: Option<Arc<FileOrigin>>,
}
struct FileOrigin {
    path: PathBuf,
    handle: same_file::Handle,
    content_hash: String,
}
impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credential").field("secrets", &"[redacted]").field("expires_at_ms", &self.expires_at_ms)
            .field("plan", &self.plan).field("has_usage_scope", &self.has_usage_scope).finish()
    }
}
impl Credential {
    pub(crate) fn bind_file(&mut self, path: PathBuf, handle: same_file::Handle, bytes: &[u8]) {
        self.file_origin = Some(Arc::new(FileOrigin { path, handle, content_hash: fingerprint(bytes) }));
    }
    pub(crate) fn same_file_origin(&self, other: &Self) -> bool {
        match (&self.file_origin, &other.file_origin) {
            (None, None) => true,
            (Some(a), Some(b)) => a.path == b.path && a.handle == b.handle && a.content_hash == b.content_hash,
            _ => false,
        }
    }
    pub fn access_token(&self) -> &str { &self.access_token }
    pub fn refresh_token(&self) -> Option<&str> { self.refresh_token.as_deref() }
    pub fn fingerprint(&self) -> &str { &self.fingerprint }
    pub fn needs_refresh(&self, now_ms: i64, rejected_access_token: Option<&str>) -> bool {
        rejected_access_token == Some(self.access_token.as_str()) || self.expires_at_ms.is_some_and(|e| e <= now_ms.saturating_add(60_000))
    }
    pub fn check(&self, now_ms: i64, rejected: Option<&str>, allow_refresh: bool) -> Result<bool, Error> {
        let needed = self.needs_refresh(now_ms, rejected);
        if needed && !allow_refresh { return Err(Error::RefreshDisabled); }
        if needed && self.refresh_token.is_none() { return Err(Error::NotConnected); }
        Ok(needed)
    }
}
fn text(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|s| !s.trim().is_empty())
}
fn valid_token(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 16_384 && s.bytes().all(|b| (33..127).contains(&b))
}
pub fn parse_credential(input: &str) -> Result<Credential, Error> {
    let root: Value = serde_json::from_str(input).map_err(|_| Error::InvalidCredential)?;
    parse_credential_value(&root)
}
pub fn parse_credential_value(root: &Value) -> Result<Credential, Error> {
    let oauth = root.get("claudeAiOauth").and_then(Value::as_object).ok_or(Error::NotConnected)?;
    let access = text(oauth.get("accessToken")).ok_or(Error::NotConnected)?;
    if !valid_token(access) { return Err(Error::InvalidCredential); }
    let refresh = text(oauth.get("refreshToken"));
    if refresh.is_some_and(|t| !valid_token(t)) { return Err(Error::InvalidCredential); }
    let expiry = match oauth.get("expiresAt") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().filter(|n| *n > 0 && *n <= MAX_UNIX_MILLIS).ok_or(Error::InvalidCredential)?),
    };
    let has_scope = match oauth.get("scopes").and_then(Value::as_array) {
        None => true,
        Some(a) => a.iter().any(|v| v.as_str() == Some("user:profile")),
    };
    let hash = fingerprint(format!("{}\n{}\n{}", access, refresh.unwrap_or(""), expiry.map(|v| v.to_string()).unwrap_or_default()).as_bytes());
    Ok(Credential { access_token: access.to_owned(), refresh_token: refresh.map(str::to_owned), expires_at_ms: expiry,
        plan: text(oauth.get("subscriptionType")).map(str::to_owned), has_usage_scope: has_scope, fingerprint: hash, file_origin: None })
}

/// Parse a successful response and merge into a fresh reread of the credential JSON.
/// The caller must verify the original fingerprint before using this value; never
/// persist it without ACL-preserving atomic replacement and recovery journaling.
pub fn merge_refresh(current: &Credential, latest_root: &Value, response: &str, now_ms: i64) -> Result<Value, Error> {
    if parse_credential_value(latest_root)?.fingerprint() != current.fingerprint() { return Err(Error::AccountChanged); }
    let body: Value = serde_json::from_str(response).map_err(|_| Error::InvalidResponse)?;
    let access = text(body.get("access_token")).filter(|s| valid_token(s)).ok_or(Error::InvalidResponse)?;
    let refresh = match body.get("refresh_token") {
        None | Some(Value::Null) => current.refresh_token().ok_or(Error::InvalidResponse)?,
        v => text(v).filter(|s| valid_token(s)).ok_or(Error::InvalidResponse)?,
    };
    let seconds = body.get("expires_in").and_then(Value::as_i64).filter(|s| *s > 0 && *s <= 31_536_000).ok_or(Error::InvalidResponse)?;
    let expires = now_ms.checked_add(seconds * 1000).filter(|n| *n > 0 && *n <= MAX_UNIX_MILLIS).ok_or(Error::InvalidResponse)?;
    if let Some(value) = body.get("token_type").filter(|v| !v.is_null()) {
        if !text(Some(value)).is_some_and(|s| s.eq_ignore_ascii_case("Bearer")) { return Err(Error::InvalidResponse); }
    }
    let scopes = match body.get("scope").filter(|v| !v.is_null()) {
        Some(v) => Some(text(Some(v)).ok_or(Error::InvalidResponse)?.split(' ').filter(|s| !s.is_empty()).collect::<Vec<_>>()),
        None => None,
    };
    let mut result = latest_root.clone();
    let oauth: &mut Map<String, Value> = result.get_mut("claudeAiOauth").and_then(Value::as_object_mut).ok_or(Error::InvalidCredential)?;
    oauth.insert("accessToken".into(), json!(access));
    oauth.insert("refreshToken".into(), json!(refresh));
    oauth.insert("expiresAt".into(), json!(expires));
    if let Some(scopes) = scopes { oauth.insert("scopes".into(), json!(scopes)); }
    Ok(result)
}

/// Builds the exact fixed-endpoint payload. The returned value contains a secret.
pub fn refresh_request_body(credential: &Credential) -> Result<Value, Error> {
    Ok(json!({"grant_type":"refresh_token", "refresh_token":credential.refresh_token().ok_or(Error::NotConnected)?, "client_id":CLIENT_ID}))
}

/// Failure cooldown keyed by caller-supplied normalized credential path and token fingerprint.
#[derive(Default)]
pub struct RefreshFailures { failures: HashMap<String, (String, Error, i64)> }
impl RefreshFailures {
    pub fn check(&self, key: &str, credential: &Credential, now: i64) -> Option<Error> {
        self.failures.get(&key.to_lowercase()).filter(|(fp, _, until)| fp == credential.fingerprint() && now < *until).map(|(_, err, _)| err.clone())
    }
    pub fn record(&mut self, key: &str, credential: &Credential, status: u16, body: &str, now: i64, retry_after: Option<&str>) -> Error {
        let invalid_grant = serde_json::from_str::<Value>(body).ok().and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned)).as_deref() == Some("invalid_grant");
        let rejected = status == 401 || (status == 400 && invalid_grant);
        let until = if rejected { i64::MAX } else { crate::usage::retry_at(now, retry_after, 60) };
        let error = if rejected { Error::NotConnected } else if status == 429 { Error::RateLimited { retry_at: until } } else { Error::Http(status) };
        self.failures.insert(key.to_lowercase(), (credential.fingerprint().to_string(), error.clone(), until));
        error
    }
    pub fn clear(&mut self, key: &str) { self.failures.remove(&key.to_lowercase()); }
}

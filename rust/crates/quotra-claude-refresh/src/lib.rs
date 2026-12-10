//! Pure protocol pieces plus guarded preflight and an experimental transport.
//!
//! Production network exchange and credential updates are deliberately disabled.
//! See the README for the limitations of the Windows read-only preflight.
pub mod transport;
// An in-memory test model only; it is not compiled into production builds.
#[cfg(test)]
mod transaction_model;
#[cfg(windows)]
pub mod windows_guard;
use quotra_claude::oauth;
use serde_json::{json, Map, Value};
use std::fmt;

pub const TOKEN_ENDPOINT: &str = oauth::TOKEN_ENDPOINT;
pub const CLIENT_ID: &str = oauth::CLIENT_ID;
pub const MAX_JSON_BYTES: usize = 1024 * 1024;

/// Deliberately sanitized: neither errors nor their Debug output contain inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidCredential,
    MissingRefreshToken,
    InvalidResponse,
    AccountChanged,
    InputTooLarge,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidCredential => "invalid credential",
            Self::MissingRefreshToken => "missing refresh token",
            Self::InvalidResponse => "invalid refresh response; rotation may have occurred",
            Self::AccountChanged => "credential account changed; rotation may have occurred",
            Self::InputTooLarge => "input exceeds size limit; rotation may have occurred",
        })
    }
}
impl std::error::Error for Error {}

/// A deliberately exposed secret-bearing JSON string. Never log `expose()`.
/// Debug is redacted, but memory is not locked or reliably zeroized.
pub struct SecretJson(String);
impl SecretJson {
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl fmt::Debug for SecretJson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretJson([REDACTED])")
    }
}

/// Validated snapshot. Construction performs no file or network operations.
pub struct PreparedRefresh {
    credential: oauth::Credential,
    original: Value,
}
impl fmt::Debug for PreparedRefresh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PreparedRefresh([REDACTED])")
    }
}
impl PreparedRefresh {
    /// Explicitly prepare a refresh from caller-supplied JSON. This does not
    /// determine whether refresh is necessary and does not grant permission
    /// to execute a refresh. Accepts an optional UTF-8 BOM, like the file reader.
    pub fn prepare(credential_json: &str) -> Result<Self, Error> {
        let root = parse_credential_json(credential_json)?;
        let credential =
            oauth::parse_credential_value(&root).map_err(|_| Error::InvalidCredential)?;
        if credential.refresh_token().is_none() {
            return Err(Error::MissingRefreshToken);
        }
        Ok(Self {
            credential,
            original: root,
        })
    }

    /// Exact C# JSON body. POST only to `TOKEN_ENDPOINT`, with `Accept:
    /// application/json` and `Content-Type: application/json; charset=utf-8`.
    /// It contains the refresh token; constructing it sends nothing.
    pub fn request_body(&self) -> SecretJson {
        SecretJson(json!({"grant_type":"refresh_token", "refresh_token":self.credential.refresh_token().expect("validated"), "client_id":CLIENT_ID}).to_string())
    }

    /// Stage a *successful* HTTP response. There is no implicit HTTP call.
    /// Only call for a complete 2xx response. Any transport failure, timeout,
    /// oversized/invalid response, or cancellation after a request was sent may
    /// already have consumed the old token; do not blindly retry.
    pub fn stage(self, response: &str, now_ms: i64) -> Result<PendingRefresh, Error> {
        if response.len() > MAX_JSON_BYTES {
            return Err(Error::InputTooLarge);
        }
        let merged = oauth::merge_refresh(&self.credential, &self.original, response, now_ms)
            .map_err(|_| Error::InvalidResponse)?;
        let source = merged
            .get("claudeAiOauth")
            .and_then(Value::as_object)
            .ok_or(Error::InvalidResponse)?;
        let has_scope = serde_json::from_str::<Value>(response)
            .map_err(|_| Error::InvalidResponse)?
            .get("scope")
            .is_some_and(|v| !v.is_null());
        let mut update = Map::new();
        for key in ["accessToken", "refreshToken", "expiresAt"] {
            update.insert(
                key.to_owned(),
                source.get(key).ok_or(Error::InvalidResponse)?.clone(),
            );
        }
        if has_scope {
            update.insert(
                "scopes".into(),
                source.get("scopes").ok_or(Error::InvalidResponse)?.clone(),
            );
        }
        Ok(PendingRefresh {
            original: self.credential,
            update,
        })
    }
}

/// A validated response which may contain a newly rotated refresh token.
/// Kept in memory only. Losing this value may require reauthentication.
pub struct PendingRefresh {
    original: oauth::Credential,
    update: Map<String, Value>,
}
impl fmt::Debug for PendingRefresh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PendingRefresh([REDACTED])")
    }
}
impl PendingRefresh {
    /// C#-compatible *data shape*, not a protected or durable recovery record.
    /// This returns plaintext secrets and does not perform persistence.
    pub fn recovery_json(&self) -> SecretJson {
        SecretJson(
            json!({"originalFingerprint":self.original.fingerprint(), "oauth":self.update})
                .to_string(),
        )
    }

    /// Merge into a freshly read document only if the OAuth fingerprint matches.
    /// Leaves unrelated root/OAuth fields intact. This does NOT verify file identity
    /// or make the later check-and-replace atomic against non-cooperating writers.
    /// Keep `self` on error so callers can retain the rotated material.
    pub fn merge_into(&self, latest_json: &str) -> Result<SecretJson, Error> {
        let mut latest = parse_credential_json(latest_json)?;
        let credential =
            oauth::parse_credential_value(&latest).map_err(|_| Error::InvalidCredential)?;
        if credential.fingerprint() != self.original.fingerprint() {
            return Err(Error::AccountChanged);
        }
        let target = latest
            .get_mut("claudeAiOauth")
            .and_then(Value::as_object_mut)
            .ok_or(Error::InvalidCredential)?;
        for (k, v) in &self.update {
            target.insert(k.clone(), v.clone());
        }
        Ok(SecretJson(latest.to_string()))
    }
}

/// Pure recovery of the C#-shaped pending value. This does not read a journal,
/// protect or flush one, establish file identity, or persist the returned JSON.
/// A changed account leaves recovery material untouched in the caller's input.
pub fn recover_pending(latest_json: &str, recovery_json: &str) -> Result<SecretJson, Error> {
    let mut latest = parse_credential_json(latest_json)?;
    let current = oauth::parse_credential_value(&latest).map_err(|_| Error::InvalidCredential)?;
    if recovery_json.len() > MAX_JSON_BYTES {
        return Err(Error::InputTooLarge);
    }
    let record: Value = serde_json::from_str(recovery_json).map_err(|_| Error::InvalidResponse)?;
    let fingerprint = record
        .get("originalFingerprint")
        .and_then(Value::as_str)
        .ok_or(Error::InvalidResponse)?;
    if fingerprint != current.fingerprint() {
        return Err(Error::AccountChanged);
    }
    let update = record
        .get("oauth")
        .and_then(Value::as_object)
        .ok_or(Error::InvalidResponse)?;
    for key in ["accessToken", "refreshToken", "expiresAt"] {
        if !update.contains_key(key) || update[key].is_null() {
            return Err(Error::InvalidResponse);
        }
    }
    if let Some(scopes) = update.get("scopes") {
        if !scopes
            .as_array()
            .is_some_and(|a| a.iter().all(Value::is_string))
        {
            return Err(Error::InvalidResponse);
        }
    }
    let target = latest
        .get_mut("claudeAiOauth")
        .and_then(Value::as_object_mut)
        .ok_or(Error::InvalidCredential)?;
    for key in ["accessToken", "refreshToken", "expiresAt", "scopes"] {
        if let Some(value) = update.get(key) {
            target.insert(key.to_owned(), value.clone());
        }
    }
    let validated = oauth::parse_credential_value(&latest).map_err(|_| Error::InvalidResponse)?;
    if validated.refresh_token().is_none() || validated.expires_at_ms.is_none() {
        return Err(Error::InvalidResponse);
    }
    Ok(SecretJson(latest.to_string()))
}

fn parse_credential_json(text: &str) -> Result<Value, Error> {
    if text.len() > MAX_JSON_BYTES {
        return Err(Error::InputTooLarge);
    }
    let root: Value = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text))
        .map_err(|_| Error::InvalidCredential)?;
    if !root.is_object() {
        return Err(Error::InvalidCredential);
    }
    Ok(root)
}

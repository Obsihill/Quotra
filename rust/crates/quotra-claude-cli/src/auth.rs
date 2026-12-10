use serde_json::{Map, Value};
use uuid::Uuid;

pub const MAX_AUTH_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum AuthError {
    TooLarge,
    Malformed,
    Incomplete,
    InvalidField,
    InvalidIdentity,
    ConflictingIdentity,
    DifferentConfig,
    InconsistentExit,
}

/// Account identifiers are sensitive; Debug deliberately does not expose them.
#[derive(Clone, Eq, PartialEq)]
pub struct AuthStatus {
    logged_in: bool,
    subscription: Option<String>,
    account: Option<Uuid>,
    organization: Option<Uuid>,
    email: Option<String>,
    config_directory: Option<String>,
}
impl std::fmt::Debug for AuthStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthStatus([redacted])")
    }
}
impl AuthStatus {
    pub fn logged_in(&self) -> bool {
        self.logged_in
    }
    pub fn is_subscription_login(&self) -> bool {
        self.logged_in && self.subscription.is_some()
    }
    pub fn subscription(&self) -> Option<&str> {
        self.subscription.as_deref()
    }
    pub fn account(&self) -> Option<Uuid> {
        self.account
    }
    pub fn organization(&self) -> Option<Uuid> {
        self.organization
    }
    pub fn email(&self) -> Option<&str> {
        self.email.as_deref()
    }
    pub fn has_stable_identity(&self) -> bool {
        self.account.is_some() || (self.organization.is_some() && self.email.is_some())
    }
}

/// Parses injected UTF-8 output and exit code. `same_config` must securely
/// compare the supplied path with the independently chosen expected home.
/// No default path or filesystem-based normalization is attempted.
pub fn parse_auth_status(
    json: &str,
    exit_code: i32,
    same_config: impl FnOnce(&str) -> bool,
) -> Result<AuthStatus, AuthError> {
    if json.len() > MAX_AUTH_BYTES {
        return Err(AuthError::TooLarge);
    }
    let value: Value = serde_json::from_str(json).map_err(|_| AuthError::Malformed)?;
    if depth(&value) > 16 {
        return Err(AuthError::Malformed);
    }
    let root = value.as_object().ok_or(AuthError::Incomplete)?;
    let logged_in = root
        .get("loggedIn")
        .and_then(Value::as_bool)
        .ok_or(AuthError::Incomplete)?;
    if !logged_in {
        return Ok(AuthStatus {
            logged_in,
            subscription: None,
            account: None,
            organization: None,
            email: None,
            config_directory: None,
        });
    }
    let auth = text(root, "authMethod")?;
    let subscription = text(root, "subscriptionType")?;
    let provider = text(root, "apiProvider")?;
    let config_directory = text(root, "configDirectory")?;
    if let Some(config) = &config_directory {
        if !same_config(config) {
            return Err(AuthError::DifferentConfig);
        }
    }
    let account = identity(
        root,
        &["accountUuid", "account_uuid", "userUuid", "user_uuid"],
    )?;
    let organization = identity(
        root,
        &["organizationUuid", "organization_uuid", "orgId", "orgUuid"],
    )?;
    let email = text(root, "email")?;
    if let Some(email) = &email {
        if email.encode_utf16().count() > 254
            || email.chars().any(char::is_control)
            || !email.contains('@')
        {
            return Err(AuthError::InvalidIdentity);
        }
    }
    let first_party = provider.as_deref().is_none_or(|p| {
        p.eq_ignore_ascii_case("firstParty") || p.eq_ignore_ascii_case("claude.ai")
    });
    let oauth = auth.as_deref().is_some_and(|a| {
        a.eq_ignore_ascii_case("claude.ai") || a.eq_ignore_ascii_case("oauth_token")
    });
    let plan = subscription.as_deref().map(str::to_ascii_lowercase);
    let eligible = first_party
        && oauth
        && matches!(
            plan.as_deref(),
            Some("free" | "pro" | "max" | "team" | "enterprise")
        );
    if exit_code != 0 {
        return Err(AuthError::InconsistentExit);
    }
    Ok(AuthStatus {
        logged_in,
        subscription: if eligible { plan } else { None },
        account: if eligible { account } else { None },
        organization: if eligible { organization } else { None },
        email: if eligible { email } else { None },
        config_directory,
    })
}

pub fn same_stable_identity(a: &AuthStatus, b: &AuthStatus) -> bool {
    a.has_stable_identity()
        && b.has_stable_identity()
        && a.account == b.account
        && a.organization == b.organization
        && match (&a.email, &b.email) {
            (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
            (None, None) => true,
            _ => false,
        }
}

fn depth(v: &Value) -> usize {
    match v {
        Value::Array(a) => 1 + a.iter().map(depth).max().unwrap_or(0),
        Value::Object(m) => 1 + m.values().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}
fn text(root: &Map<String, Value>, field: &str) -> Result<Option<String>, AuthError> {
    match root.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let s = s.trim();
            Ok((!s.is_empty()).then(|| s.to_owned()))
        }
        _ => Err(AuthError::InvalidField),
    }
}
fn identity(root: &Map<String, Value>, names: &[&str]) -> Result<Option<Uuid>, AuthError> {
    let mut found = None;
    for name in names {
        let Some(value) = root.get(*name) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        let raw = value.as_str().ok_or(AuthError::InvalidIdentity)?;
        if raw.trim().is_empty() {
            return Err(AuthError::InvalidIdentity);
        }
        let raw = raw.trim();
        // Guid.TryParse accepts N, D, B and P; reject UUID URNs accepted by
        // uuid::parse_str but not by .NET. The uncommon X form is unsupported.
        let inner = if (raw.starts_with('{') && raw.ends_with('}'))
            || (raw.starts_with('(') && raw.ends_with(')'))
        {
            &raw[1..raw.len() - 1]
        } else {
            raw
        };
        let valid_shape = (inner.len() == 32 && inner.bytes().all(|b| b.is_ascii_hexdigit()))
            || (inner.len() == 36
                && inner.bytes().enumerate().all(|(i, b)| {
                    if [8, 13, 18, 23].contains(&i) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                }));
        if !valid_shape || (inner.len() == 32 && inner.len() != raw.len()) {
            return Err(AuthError::InvalidIdentity);
        }
        let parsed = Uuid::parse_str(inner).map_err(|_| AuthError::InvalidIdentity)?;
        if found.is_some_and(|old| old != parsed) {
            return Err(AuthError::ConflictingIdentity);
        }
        found = Some(parsed);
    }
    Ok(found)
}

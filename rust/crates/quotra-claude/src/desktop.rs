//! Injected, read-only Desktop usage flow. No cookie discovery or HTTP implementation.
//! Only the Claude Desktop application's sessionKey may be supplied; never read a
//! general browser profile or log the session. The adapter is a security boundary.
use crate::{fingerprint, identity::{self, Identity}, usage::{self, Snapshot, UsageBackoff}, Error};
use serde_json::Value;
use std::fmt;

/// A Desktop session plus lastActiveOrg. Debug output never exposes either value.
#[derive(Clone, PartialEq, Eq)]
pub struct Session {
    session_key: String,
    organization_id: Option<String>,
}
impl Session {
    pub fn new(session_key: String, organization_id: Option<String>) -> Result<Self, Error> {
        identity::validate_session(&session_key)?;
        Ok(Self { session_key, organization_id })
    }
    pub fn session_key(&self) -> &str { &self.session_key }
    pub fn organization_id(&self) -> Option<&str> { self.organization_id.as_deref() }
}
impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("Session([redacted])") }
}

/// Implement with current-user Claude Desktop cookie reads and a hash of the
/// current Code access token. A Code token is never passed to this API.
pub trait SessionSource {
    fn read_session(&mut self) -> Result<Option<Session>, Error>;
    fn code_token_hash(&mut self) -> Result<Option<String>, Error>;
}

/// Only these endpoints are queried. Usage organization IDs are validated GUIDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request { Organizations, Account, Usage(String) }
impl Request {
    pub fn url(&self) -> Result<String, Error> {
        Ok(match self {
            Self::Organizations => "https://claude.ai/api/organizations".to_owned(),
            Self::Account => "https://claude.ai/api/account".to_owned(),
            Self::Usage(organization) => {
                let id = uuid::Uuid::parse_str(organization).map_err(|_| Error::InvalidResponse)?;
                format!("https://claude.ai/api/organizations/{id}/usage")
            }
        })
    }
}
/// May contain private data. Never log the body.
pub struct Response { pub status: u16, pub retry_after: Option<String>, pub body: String }
/// Use only Request::url(), disable redirects and cookie jars, send Accept JSON,
/// `Referer: https://claude.ai/settings/usage` and `Cookie: sessionKey=<session>`,
/// enforce a 10-second timeout, and never log headers or response bodies.
pub trait Transport {
    fn get(&mut self, request: &Request, session: &str) -> Result<Response, Error>;
}
fn get_body<T: Transport>(transport: &mut T, request: &Request, session: &str, now: i64, backoff: &mut UsageBackoff) -> Result<String, Error> {
    backoff.check(now)?;
    let response = transport.get(request, session)?;
    usage::classify_usage_http(response.status, now, response.retry_after.as_deref(), backoff)?;
    Ok(response.body)
}
fn get_json<T: Transport>(transport: &mut T, request: &Request, session: &str, now: i64, backoff: &mut UsageBackoff) -> Result<Value, Error> {
    let body = get_body(transport, request, session, now, backoff)?;
    serde_json::from_str(&body).map_err(|_| Error::InvalidResponse)
}
/// Fetch Desktop usage and reject a result if the session or Code access token
/// changes before completion. `expected` must come from a server-verified OAuth
/// profile, never from local client metadata. `code_credential_exists` must
/// reflect whether a Code credential file existed at the start of the attempt.
/// Callers retain responsibility for ensuring neither credential changed while
/// establishing `expected`, and for cancellation/time budgets in their adapters.
pub fn fetch<S: SessionSource, T: Transport>(source: &mut S, transport: &mut T,
    code_credential_exists: bool, expected: Option<&Identity>, now: i64,
    backoff: &mut UsageBackoff) -> Result<Snapshot, Error> {
    backoff.check(now)?;
    let token_before = source.code_token_hash()?;
    if code_credential_exists && token_before.is_none() { return Err(Error::NotConnected); }
    if (code_credential_exists || token_before.is_some()) && expected.is_none() { return Err(Error::NotConnected); }
    let session = source.read_session()?.ok_or(Error::NotConnected)?;
    let organizations = get_json(transport, &Request::Organizations, session.session_key(), now, backoff)?;
    let selected = identity::select_organization(&organizations,
        expected.map(|identity| identity.organization_uuid.as_str()).or(session.organization_id()))
        .map_err(|error| if expected.is_some() && error == Error::AmbiguousOrganization { Error::AccountChanged } else { error })?;
    let account = get_json(transport, &Request::Account, session.session_key(), now, backoff)?;
    let owner = Identity::from_desktop(&account, &selected);
    identity::validate_desktop_owner(code_credential_exists || token_before.is_some(), expected, owner.as_ref())?;
    let body = get_body(transport, &Request::Usage(selected.clone()), session.session_key(), now, backoff)?;
    let mut snapshot = usage::parse_usage(&body, None)?;
    let token_after = source.code_token_hash()?;
    let session_after = source.read_session()?;
    if token_before != token_after || session_after.as_ref() != Some(&session) { return Err(Error::AccountChanged); }
    let scope = owner.map(|id| id.history_id()).unwrap_or_else(|| fingerprint(selected.as_bytes())[..16].to_owned());
    snapshot.history_key = format!("claude-desktop-{scope}-{}", snapshot.primary_label);
    snapshot.note = Some("Claude Desktop 기존 로그인으로 자동 조회".to_owned());
    Ok(snapshot)
}

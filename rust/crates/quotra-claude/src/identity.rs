use crate::{fingerprint, Error};
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity { pub account_uuid: String, pub organization_uuid: String }
impl Identity {
    pub fn new(account: &str, organization: &str) -> Option<Self> {
        Some(Self { account_uuid: Uuid::parse_str(account).ok()?.to_string(), organization_uuid: Uuid::parse_str(organization).ok()?.to_string() })
    }
    pub fn from_oauth(value: &Value) -> Option<Self> {
        Self::new(value.get("account")?.get("uuid")?.as_str()?, value.get("organization")?.get("uuid")?.as_str()?)
    }
    pub fn from_desktop(value: &Value, organization: &str) -> Option<Self> {
        let account = value.get("account").unwrap_or(value);
        Self::new(account.get("uuid")?.as_str()?, organization)
    }
    pub fn history_id(&self) -> String { fingerprint(format!("{}:{}", self.account_uuid, self.organization_uuid).as_bytes())[..16].to_string() }
}
pub fn select_organization(root: &Value, preferred: Option<&str>) -> Result<String, Error> {
    let choices: Vec<String> = root.as_array().ok_or(Error::InvalidResponse)?.iter().filter_map(|org| {
        let uuid = org.get("uuid")?.as_str()?;
        Uuid::parse_str(uuid).ok()?;
        let allowed = org.get("capabilities").and_then(Value::as_array).map_or(true, |a| a.iter().any(|v| v.as_str() == Some("chat")));
        allowed.then(|| uuid.to_owned())
    }).collect();
    if let Some(id) = preferred.and_then(|p| Uuid::parse_str(p).ok()).map(|id| id.to_string()) {
        return choices.iter().any(|c| c.eq_ignore_ascii_case(&id)).then_some(id).ok_or(Error::AmbiguousOrganization);
    }
    if choices.len() == 1 { Ok(choices[0].clone()) } else { Err(Error::AmbiguousOrganization) }
}
pub fn validate_session(session: &str) -> Result<&str, Error> {
    if !(8..=8192).contains(&session.len()) || !session.bytes().all(|c| (33..127).contains(&c) && c != b';' && c != b',') { return Err(Error::UnsafeSession); }
    Ok(session)
}
/// Bind a Desktop result only when Code's server-verified owner is known and matches.
pub fn validate_desktop_owner(code_credential_exists: bool, expected: Option<&Identity>, desktop: Option<&Identity>) -> Result<(), Error> {
    if code_credential_exists && expected.is_none() { return Err(Error::NotConnected); }
    if let Some(expected) = expected {
        if desktop != Some(expected) { return Err(Error::AccountChanged); }
    }
    Ok(())
}
/// Enforce account continuity before accepting a CLI result; absent IDs do not
/// contradict a verified owner, but an unverified Code login is never accepted.
pub fn validate_cli_owner(code_credential_exists: bool, expected: Option<&Identity>, reported_account: Option<&str>, reported_org: Option<&str>, reported_email: Option<&str>) -> Result<(), Error> {
    if code_credential_exists && expected.is_none() { return Err(Error::NotConnected); }
    if let Some(owner) = expected {
        if reported_account.is_some_and(|a| !a.eq_ignore_ascii_case(&owner.account_uuid)) || reported_org.is_some_and(|o| !o.eq_ignore_ascii_case(&owner.organization_uuid)) { return Err(Error::AccountChanged); }
    } else if reported_org.is_none() || (reported_account.is_none() && reported_email.is_none()) { return Err(Error::NotConnected); }
    Ok(())
}

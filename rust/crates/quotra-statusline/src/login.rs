use super::{ensure_dirs, fingerprint, read_checked, Bridge, Error, MAX_SETTINGS_BYTES};
use quotra_claude::{identity::Identity, oauth::parse_credential_value};
use serde_json::Value;

fn account_key(value: &Value) -> Option<String> {
    let id = Identity::new(
        value.get("accountUuid")?.as_str()?,
        value.get("organizationUuid")?.as_str()?,
    )?;
    Some(fingerprint(
        format!("claude-login:{}:{}", id.account_uuid, id.organization_uuid).as_bytes(),
    ))
}

impl Bridge {
    /// A local partition for a status line session and its forecast, never
    /// authorization to read a different login's samples or make a request.
    pub fn login_key(&self, bytes: &[u8]) -> Result<String, Error> {
        let Ok(root) = serde_json::from_slice::<Value>(bytes) else {
            return Ok(fingerprint(bytes));
        };
        let Ok(credential) = parse_credential_value(&root) else {
            return Ok(fingerprint(bytes));
        };
        if let Some(key) = account_key(&root["claudeAiOauth"]) {
            return Ok(key);
        }
        ensure_dirs(&self.home, false)?;
        // Claude Code stores global account details next to the default
        // .claude directory, or within a CLAUDE_CONFIG_DIR profile.
        let config = if self.home.file_name().is_some_and(|name| name == ".claude") {
            self.home.with_file_name(".claude.json")
        } else {
            self.home.join(".claude.json")
        };
        if let Some(file) = read_checked(&config, MAX_SETTINGS_BYTES)? {
            let data: Value = serde_json::from_slice(&file.bytes).map_err(|_| Error::Changed)?;
            if let Some(key) = account_key(&data["oauthAccount"]) {
                return Ok(key);
            }
        }
        // Without a stable pair of IDs, tolerate expiry, whitespace and plan
        // updates only while the access token remains the same.
        Ok(fingerprint(credential.access_token().as_bytes()))
    }
}

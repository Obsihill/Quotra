//! Provider keys are stored only in Windows PasswordVault; no plaintext fallback.
use crate::ProviderError;
pub const COMMAND_CODE_RESOURCE: &str = "Quotra.CommandCode";
pub const OPENCODE_RESOURCE: &str = "Quotra.OpenCodeGo";
pub const ACCOUNT: &str = "api-key";

pub trait CredentialStore {
    fn load(&self, resource: &str) -> Result<Option<String>, ProviderError>;
    fn save(&self, resource: &str, key: &str) -> Result<(), ProviderError>;
    fn delete(&self, resource: &str) -> Result<(), ProviderError>;
}
pub struct WindowsVault;
#[cfg(windows)]
impl CredentialStore for WindowsVault {
    fn load(&self, resource: &str) -> Result<Option<String>, ProviderError> {
        use windows::{core::HSTRING, Security::Credentials::PasswordVault};
        let vault = PasswordVault::new().map_err(|_| ProviderError("Windows credential vault unavailable".into()))?;
        let credential = match vault.Retrieve(&HSTRING::from(resource), &HSTRING::from(ACCOUNT)) { Ok(c) => c, Err(_) => return Ok(None) };
        credential.RetrievePassword().map_err(|_| ProviderError("Windows credential retrieval failed".into()))?;
        let secret = credential.Password().map_err(|_| ProviderError("Windows credential retrieval failed".into()))?;
        Ok(Some(secret.to_string_lossy()))
    }
    fn save(&self, resource: &str, key: &str) -> Result<(), ProviderError> {
        use windows::{core::HSTRING, Security::Credentials::{PasswordCredential, PasswordVault}};
        let key = if resource == COMMAND_CODE_RESOURCE { crate::command_code::normalize_key(key)? } else { key.trim() };
        let vault = PasswordVault::new().map_err(|_| ProviderError("Windows credential vault unavailable".into()))?;
        if resource == OPENCODE_RESOURCE {
            if let Ok(old) = vault.Retrieve(&HSTRING::from(resource), &HSTRING::from(ACCOUNT)) {
                vault.Remove(&old).map_err(|_| ProviderError("Windows credential delete failed".into()))?;
            }
        }
        let cred = PasswordCredential::CreatePasswordCredential(&HSTRING::from(resource), &HSTRING::from(ACCOUNT), &HSTRING::from(key)).map_err(|_| ProviderError("Windows credential creation failed".into()))?;
        vault.Add(&cred).map_err(|_| ProviderError("Windows credential save failed".into()))
    }
    fn delete(&self, resource: &str) -> Result<(), ProviderError> {
        use windows::{core::HSTRING, Security::Credentials::PasswordVault};
        let vault = PasswordVault::new().map_err(|_| ProviderError("Windows credential vault unavailable".into()))?;
        match vault.Retrieve(&HSTRING::from(resource), &HSTRING::from(ACCOUNT)) { Ok(c) => vault.Remove(&c).map_err(|_| ProviderError("Windows credential delete failed".into())), Err(_) => Ok(()) }
    }
}
#[cfg(not(windows))]
impl CredentialStore for WindowsVault {
    fn load(&self, _: &str) -> Result<Option<String>, ProviderError> { Err(ProviderError("Windows credential vault unavailable on this platform".into())) }
    fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> { Err(ProviderError("Windows credential vault unavailable on this platform".into())) }
    fn delete(&self, _: &str) -> Result<(), ProviderError> { Err(ProviderError("Windows credential vault unavailable on this platform".into())) }
}

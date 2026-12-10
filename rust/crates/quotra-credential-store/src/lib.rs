//! Explicit fixed-target Credential Manager access with indeterminate mutation errors.

use std::fmt;
use zeroize::Zeroizing;

/// Fixed identifiers only. They deliberately do not name the C# PasswordVault resources.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Provider {
    CommandCode,
    OpenCodeGo,
}

impl Provider {
    pub fn target(self) -> &'static str {
        match self {
            Self::CommandCode => "QuotraRust.v1.CommandCode.api-key",
            Self::OpenCodeGo => "QuotraRust.v1.OpenCodeGo.api-key",
        }
    }
}

/// Versioned UTF-8 blob for these distinct targets; not an original-vault migration format.
pub const MAGIC: &[u8] = b"QuotraRust\0v1\0";
pub const MAX_BLOB_BYTES: usize = 2560;

/// Fixed diagnostics, deliberately omitting OS messages, target values and secrets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Unavailable,
    Corrupt,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Error::Unavailable => "Credential storage unavailable.",
            Error::Corrupt => "Credential data is invalid.",
        })
    }
}
impl std::error::Error for Error {}

/// Injected raw read, deliberately not a mutation or atomicity contract.
/// Implementations must not log secret blobs. None means confirmed absence only.
pub trait RawReader {
    fn read(&self, provider: Provider) -> Result<Option<Zeroizing<Vec<u8>>>, Error>;
}

impl<R: RawReader + ?Sized> RawReader for &R {
    fn read(&self, provider: Provider) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        (**self).read(provider)
    }
}

/// An error from a mutation does not say whether the mutation occurred.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Indeterminate;
impl fmt::Display for Indeterminate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credential change outcome unknown. Recheck before retrying.")
    }
}
impl std::error::Error for Indeterminate {}

/// Raw, injectable operations. No atomicity or error-preserves-old guarantee.
/// Implementations must not log blobs. Only explicit calls may perform IO.
pub trait RawStore: RawReader {
    fn write(&self, provider: Provider, blob: &[u8]) -> Result<(), Indeterminate>;
    fn delete(&self, provider: Provider) -> Result<(), Indeterminate>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteError {
    InvalidInput,
    Indeterminate,
}
impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidInput => "Invalid credential input; no write attempted.",
            Self::Indeterminate => "Credential change outcome unknown. Recheck before retrying.",
        })
    }
}
impl std::error::Error for WriteError {}

/// Typed facade, inert on construction. It cannot address arbitrary targets.
pub struct Store<R>(R);
impl<R: RawStore> Store<R> {
    pub fn new(raw: R) -> Self {
        Self(raw)
    }
    pub fn load(&self, provider: Provider) -> Result<Option<Zeroizing<String>>, Error> {
        Reader::new(&self.0).load(provider)
    }
    pub fn save(&self, provider: Provider, key: &str) -> Result<(), WriteError> {
        if key.trim().is_empty()
            || key.as_bytes().contains(&0)
            || key.len() > MAX_BLOB_BYTES - MAGIC.len()
        {
            return Err(WriteError::InvalidInput);
        }
        let mut blob = Zeroizing::new(Vec::with_capacity(MAGIC.len() + key.len()));
        blob.extend_from_slice(MAGIC);
        blob.extend_from_slice(key.as_bytes());
        self.0
            .write(provider, &blob)
            .map_err(|_| WriteError::Indeterminate)
    }
    pub fn delete(&self, provider: Provider) -> Result<(), Indeterminate> {
        self.0.delete(provider)
    }
}

/// Reader is inert until `load` is explicitly invoked.
pub struct Reader<R>(R);
impl<R: RawReader> Reader<R> {
    pub fn new(raw: R) -> Self {
        Self(raw)
    }

    /// Returned secret and intermediate blob are zeroized on drop. Do not log them.
    pub fn load(&self, provider: Provider) -> Result<Option<Zeroizing<String>>, Error> {
        let Some(blob) = self.0.read(provider)? else {
            return Ok(None);
        };
        if blob.len() > MAX_BLOB_BYTES {
            return Err(Error::Corrupt);
        }
        let bytes = blob.strip_prefix(MAGIC).ok_or(Error::Corrupt)?;
        if bytes.is_empty() || bytes.contains(&0) {
            return Err(Error::Corrupt);
        }
        let key = std::str::from_utf8(bytes).map_err(|_| Error::Corrupt)?;
        if key.trim().is_empty() {
            return Err(Error::Corrupt);
        }
        Ok(Some(Zeroizing::new(key.to_owned())))
    }
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{WindowsCredentialStore, WindowsRawReader};

#[cfg(test)]
mod tests;

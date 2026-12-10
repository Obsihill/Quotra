//! Claude provider building blocks, including an opt-in read-only HTTPS transport.
//! This crate does not launch CLI processes or persist rotated
//! credentials. Callers must not rotate tokens without implementing the protected,
//! recoverable storage protocol and locking described by the original provider.

pub mod cli;
pub mod credential_file;
pub mod desktop;
pub mod identity;
pub mod oauth;
pub mod statusline;
pub mod usage;

use std::fmt;

/// Sanitized failure categories; provider response bodies are never included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    NotConnected,
    AccountChanged,
    InvalidCredential,
    /// File/path was unsafe, changed during reading, or could not be read.
    UnsafeCredentialFile,
    InvalidResponse,
    RefreshDisabled,
    MissingProfileScope,
    RateLimited { retry_at: i64 },
    Forbidden,
    Http(u16),
    /// Connection, TLS, timeout, or response I/O failure; details are deliberately hidden.
    Network,
    UnsafeDiagnostic,
    UnsafeSession,
    AmbiguousOrganization,
    CliInvalid,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConnected => write!(f, "Claude login missing or expired; sign in with Claude Code or Desktop"),
            Self::AccountChanged => write!(f, "Claude account changed or does not match"),
            Self::InvalidCredential => write!(f, "Claude credential format is invalid"),
            Self::UnsafeCredentialFile => write!(f, "Claude credential file is unsafe or unreadable"),
            Self::InvalidResponse => write!(f, "Claude response format is invalid"),
            Self::RefreshDisabled => write!(f, "Claude credential requires refresh; refresh disabled"),
            Self::MissingProfileScope => write!(f, "Claude login lacks user:profile permission"),
            Self::RateLimited { retry_at } => write!(f, "Claude temporarily rate limited until {retry_at}"),
            Self::Forbidden => write!(f, "Claude usage access forbidden (HTTP 403)"),
            Self::Http(code) => write!(f, "Claude request failed (HTTP {code})"),
            Self::Network => write!(f, "Claude network request failed"),
            Self::UnsafeDiagnostic => write!(f, "Claude diagnostics require a separate test login and loopback URL"),
            Self::UnsafeSession => write!(f, "Claude Desktop session is invalid"),
            Self::AmbiguousOrganization => write!(f, "Claude organization missing or ambiguous"),
            Self::CliInvalid => write!(f, "Claude CLI response is malformed or ambiguous"),
        }
    }
}
impl std::error::Error for Error {}

/// Uppercase SHA-256 as used by the Windows provider.
pub fn fingerprint(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02X}")).collect()
}

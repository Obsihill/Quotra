//! Isolated, pure Claude CLI response parsing and fallback decisions.
//! No filesystem, processes, network, environment or user data are accessed.
#![forbid(unsafe_code)]

mod auth;
pub mod fixture_capture;
pub mod screen;
mod selection;
mod usage;

pub use auth::{parse_auth_status, same_stable_identity, AuthError, AuthStatus, MAX_AUTH_BYTES};
pub use selection::{select, Decision, OAuthOutcome, SelectionInput};
pub use usage::{
    contains_unattended_dialog, is_ready_prompt, parse_usage_capture, Usage, Window,
    MAX_CAPTURE_BYTES,
};

/// Validate the two supplied authentication observations around a parsed screen.
/// This is not proof of ownership or permission to publish: the caller must also
/// bind credentials/account changes and coordinate the eventual publication.
pub fn bind_observation(
    before: &AuthStatus,
    after: &AuthStatus,
    usage: Usage,
) -> Result<Usage, BindError> {
    if !before.is_subscription_login() || !before.has_stable_identity() {
        return Err(BindError::UnboundBefore);
    }
    if !after.is_subscription_login() || !same_stable_identity(before, after) {
        return Err(BindError::IdentityChanged);
    }
    Ok(usage)
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum BindError {
    UnboundBefore,
    IdentityChanged,
}

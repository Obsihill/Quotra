//! Pure pre-CLI decision only; neither executes nor publishes anything.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum OAuthOutcome {
    Success,
    /// Missing credentials or a recoverable OAuth error.
    Recoverable,
    /// Account change, busy, cancellation or other nonrecoverable failure.
    Fatal,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct SelectionInput {
    pub cancelled: bool,
    pub oauth: OAuthOutcome,
    /// Already independently validated and bound by the caller.
    pub statusline_valid: bool,
    /// Only a statusline associated with an existing credential is eligible.
    pub had_credential: bool,
    pub rate_limited: bool,
    pub cli_opt_in: bool,
    /// Caller handles C#'s two-minute cooldown and reset on credential change.
    pub cli_cooldown: bool,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Decision {
    Cancelled,
    OAuth,
    Fatal,
    Statusline,
    RateLimited,
    TryCli,
    NoCli,
}

/// OAuth first; a validated statusline can precede rate-limit suppression, as
/// in C#. Cancellation is prioritized even before an already valid sample.
pub fn select(input: SelectionInput) -> Decision {
    if input.cancelled {
        return Decision::Cancelled;
    }
    match input.oauth {
        OAuthOutcome::Success => return Decision::OAuth,
        OAuthOutcome::Fatal => return Decision::Fatal,
        OAuthOutcome::Recoverable => {}
    }
    if input.had_credential && input.statusline_valid {
        return Decision::Statusline;
    }
    if input.rate_limited {
        return Decision::RateLimited;
    }
    if input.cli_opt_in && !input.cli_cooldown {
        Decision::TryCli
    } else {
        Decision::NoCli
    }
}

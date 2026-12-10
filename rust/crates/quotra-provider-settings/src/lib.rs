//! Explicit provider-settings operations. See README for security and integration limits.
//! This crate performs no IO unless an operation is explicitly invoked.
use quotra_providers::{
    auth::{CredentialStore, COMMAND_CODE_RESOURCE, OPENCODE_RESOURCE},
    command_code,
    http::Transport,
    opencode,
};
use std::{
    fmt,
    sync::{Arc, Mutex},
};
use zeroize::Zeroizing;

mod uncertain;
pub use uncertain::UncertainSettings;

/// Implement only for a store that meets the replacement contract documented in README.
/// In particular, a failed save must leave the old credential intact. No blanket impl is
/// provided: the existing WindowsVault's OpenCode delete-then-add does not meet it.
pub trait AtomicCredentialStore: CredentialStore + Send + Sync {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Provider {
    CommandCode,
    OpenCode,
}
impl Provider {
    fn index(self) -> usize {
        match self {
            Self::CommandCode => 0,
            Self::OpenCode => 1,
        }
    }
    fn resource(self) -> &'static str {
        match self {
            Self::CommandCode => COMMAND_CODE_RESOURCE,
            Self::OpenCode => OPENCODE_RESOURCE,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Connect,
    VerifySaved,
    Disconnect,
    Inspect,
}

/// Fixed diagnostics: never include provider responses, transport errors, or store errors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidKey,
    NoCredential,
    VerificationFailed,
    StorageFailed,
    /// A mutation may or may not have taken effect. Recheck before retrying.
    Indeterminate,
    Stale,
    AlreadyUsed,
    WrongAction,
    Unavailable,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidKey => "Invalid API key.",
            Self::NoCredential => "No saved API key.",
            Self::VerificationFailed => "Verification failed.",
            Self::StorageFailed => "Credential storage failed.",
            Self::Indeterminate => "Credential change outcome unknown. Recheck before retrying.",
            Self::Stale => "Operation superseded.",
            Self::AlreadyUsed => "Operation already used.",
            Self::WrongAction => "Operation action does not match.",
            Self::Unavailable => "Settings backend unavailable.",
        })
    }
}
impl std::error::Error for Error {}

/// Opaque token reserved synchronously in UI event order. Clone only to retain a copy
/// for completion filtering; its action can be executed only once.
#[derive(Clone)]
pub struct Ticket {
    owner: Arc<()>,
    provider: Provider,
    action: Action,
    generation: u64,
}
impl Ticket {
    pub fn provider(&self) -> Provider {
        self.provider
    }
    pub fn action(&self) -> Action {
        self.action
    }
}
impl fmt::Debug for Ticket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ticket")
            .field("provider", &self.provider)
            .field("action", &self.action)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Slot {
    generation: u64,
    claimed: bool,
}

/// Share one instance for all operations on these resources within the process.
/// The transport and store are always supplied by the caller, never constructed here.
pub struct Settings<S, T> {
    store: S,
    transport: T,
    owner: Arc<()>,
    slots: Mutex<[Slot; 2]>,
}
impl<S: AtomicCredentialStore, T: Transport + Send + Sync> Settings<S, T> {
    pub fn new(store: S, transport: T) -> Self {
        Self {
            store,
            transport,
            owner: Arc::new(()),
            slots: Mutex::new([Slot::default(), Slot::default()]),
        }
    }

    /// Reserve before spawning a worker: later reservations supersede earlier ones.
    pub fn begin(&self, provider: Provider, action: Action) -> Result<Ticket, Error> {
        let mut slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
        let slot = &mut slots[provider.index()];
        slot.generation = slot.generation.checked_add(1).ok_or(Error::Unavailable)?;
        slot.claimed = false;
        Ok(Ticket {
            owner: Arc::clone(&self.owner),
            provider,
            action,
            generation: slot.generation,
        })
    }

    /// Use on selection/window close to prevent a pending verification from committing.
    pub fn invalidate(&self, provider: Provider) -> Result<(), Error> {
        let mut slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
        let slot = &mut slots[provider.index()];
        slot.generation = slot.generation.checked_add(1).ok_or(Error::Unavailable)?;
        slot.claimed = false;
        Ok(())
    }

    /// Check on the UI thread immediately before applying a completion. UI event handling,
    /// reservation, invalidation and publication must all run on that same thread.
    pub fn is_current(&self, ticket: &Ticket) -> bool {
        Arc::ptr_eq(&self.owner, &ticket.owner)
            && self
                .slots
                .lock()
                .map(|slots| slots[ticket.provider.index()].generation == ticket.generation)
                .unwrap_or(false)
    }

    fn claim(&self, ticket: &Ticket, expected: Action) -> Result<(), Error> {
        if !Arc::ptr_eq(&self.owner, &ticket.owner) {
            return Err(Error::Stale);
        }
        if ticket.action != expected {
            return Err(Error::WrongAction);
        }
        let mut slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
        let slot = &mut slots[ticket.provider.index()];
        if slot.generation != ticket.generation {
            return Err(Error::Stale);
        }
        if slot.claimed {
            return Err(Error::AlreadyUsed);
        }
        slot.claimed = true;
        Ok(())
    }

    fn validate<'a>(&self, provider: Provider, key: &'a str) -> Result<&'a str, Error> {
        match provider {
            Provider::CommandCode => {
                command_code::normalize_key(key).map_err(|_| Error::InvalidKey)
            }
            Provider::OpenCode => {
                // C# trims and rejects blank in the UI. Additionally reject whitespace and
                // controls that cannot safely form a single Bearer header.
                let trimmed = key.trim();
                if trimmed.is_empty()
                    || trimmed.chars().any(char::is_whitespace)
                    || key.chars().any(char::is_control)
                {
                    Err(Error::InvalidKey)
                } else {
                    Ok(trimmed)
                }
            }
        }
    }
    fn verify(&self, provider: Provider, key: &str) -> Result<(), Error> {
        // No base URL argument or diagnostics override; ignore all remote data and errors.
        let result = match provider {
            Provider::CommandCode => {
                command_code::fetch_with_key(&self.transport, command_code::DEFAULT_BASE, key)
            }
            Provider::OpenCode => opencode::fetch_with_key(&self.transport, key),
        };
        result.map(|_| ()).map_err(|_| Error::VerificationFailed)
    }
    fn current_under_lock(&self, ticket: &Ticket, slots: &[Slot; 2]) -> Result<(), Error> {
        if slots[ticket.provider.index()].generation == ticket.generation {
            Ok(())
        } else {
            Err(Error::Stale)
        }
    }

    /// Verify the candidate before atomic replacement. Never load or delete old credentials.
    /// The String is consumed, not returned or included in diagnostics.
    pub fn connect(&self, ticket: &Ticket, key: String) -> Result<(), Error> {
        let key = Zeroizing::new(key);
        self.claim(ticket, Action::Connect)?;
        let key = self.validate(ticket.provider, &key)?;
        let verified = self.verify(ticket.provider, key);
        let slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
        self.current_under_lock(ticket, &slots)?;
        verified?;
        self.store
            .save(ticket.provider.resource(), key)
            .map_err(|_| Error::StorageFailed)
    }

    /// Verify the saved credential without changing it; a failed verification never deletes it.
    pub fn verify_saved(&self, ticket: &Ticket) -> Result<(), Error> {
        self.claim(ticket, Action::VerifySaved)?;
        let saved = {
            let slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
            self.current_under_lock(ticket, &slots)?;
            self.store
                .load(ticket.provider.resource())
                .map_err(|_| Error::StorageFailed)?
        };
        let saved = Zeroizing::new(saved.ok_or(Error::NoCredential)?);
        let key = self.validate(ticket.provider, &saved)?;
        let verified = self.verify(ticket.provider, key);
        let slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
        self.current_under_lock(ticket, &slots)?;
        verified
    }

    /// Only this explicit action calls delete.
    pub fn disconnect(&self, ticket: &Ticket) -> Result<(), Error> {
        self.claim(ticket, Action::Disconnect)?;
        let slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
        self.current_under_lock(ticket, &slots)?;
        self.store
            .delete(ticket.provider.resource())
            .map_err(|_| Error::StorageFailed)
    }

    /// Return only presence, not the key. A blank stored value is treated as absent.
    pub fn inspect(&self, ticket: &Ticket) -> Result<bool, Error> {
        self.claim(ticket, Action::Inspect)?;
        let slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
        self.current_under_lock(ticket, &slots)?;
        self.store
            .load(ticket.provider.resource())
            .map(|key| {
                key.map(Zeroizing::new)
                    .is_some_and(|s| !s.trim().is_empty())
            })
            .map_err(|_| Error::StorageFailed)
    }
}

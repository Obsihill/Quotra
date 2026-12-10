//! Settings for fixed QuotraRust targets. This is deliberately not an atomic store.
use super::{Action, Error, Provider, Slot, Ticket};
use quotra_credential_store::{
    Provider as Target, RawStore, Store, WriteError, MAGIC, MAX_BLOB_BYTES,
};
use quotra_providers::{
    command_code,
    http::{Request, Response, Transport},
    opencode, ProviderError,
};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

/// One instance must be shared for UI event ordering. Construction performs no IO.
/// Every actual operation, including reads and network verification, is explicit.
pub struct UncertainSettings<R, T> {
    store: Store<R>,
    transport: T,
    owner: Arc<()>,
    slots: Mutex<[Slot; 2]>,
}

fn target(provider: Provider) -> Target {
    match provider {
        Provider::CommandCode => Target::CommandCode,
        Provider::OpenCode => Target::OpenCodeGo,
    }
}

// Check every request even if a dependency's endpoint constant changes.
struct FixedTransport<'a, T> {
    inner: &'a T,
    provider: Provider,
}
fn billing_url(url: &str, path: &str) -> bool {
    if url == path {
        return true;
    }
    let Some(query) = url
        .strip_prefix(path)
        .and_then(|s| s.strip_prefix("?orgId="))
    else {
        return false;
    };
    if query.is_empty() {
        return false;
    }
    let mut bytes = query.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            if !bytes.next().is_some_and(|x| x.is_ascii_hexdigit())
                || !bytes.next().is_some_and(|x| x.is_ascii_hexdigit())
            {
                return false;
            }
        } else if !(b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')) {
            return false;
        }
    }
    true
}
impl<T: Transport> Transport for FixedTransport<'_, T> {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        let allowed = match self.provider {
            Provider::OpenCode => request.url == "https://opencode.ai/zen/go/v1/usage",
            Provider::CommandCode => {
                request.url == "https://api.commandcode.ai/alpha/whoami?limits=1"
                    || billing_url(
                        request.url,
                        "https://api.commandcode.ai/alpha/billing/credits",
                    )
                    || billing_url(
                        request.url,
                        "https://api.commandcode.ai/alpha/billing/subscriptions",
                    )
            }
        };
        if !allowed {
            return Err(ProviderError("Unapproved verification endpoint".into()));
        }
        self.inner.get(request)
    }
}

impl<R: RawStore + Send + Sync, T: Transport + Send + Sync> UncertainSettings<R, T> {
    pub fn new(store: R, transport: T) -> Self {
        Self {
            store: Store::new(store),
            transport,
            owner: Arc::new(()),
            slots: Mutex::new([Slot::default(), Slot::default()]),
        }
    }

    /// Reserve on the serialized UI thread before scheduling any work.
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

    pub fn invalidate(&self, provider: Provider) -> Result<(), Error> {
        let mut slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
        let slot = &mut slots[provider.index()];
        slot.generation = slot.generation.checked_add(1).ok_or(Error::Unavailable)?;
        slot.claimed = false;
        Ok(())
    }

    /// Check immediately before publication, on the same event thread as begin/invalidate.
    pub fn is_current(&self, ticket: &Ticket) -> bool {
        Arc::ptr_eq(&self.owner, &ticket.owner)
            && self
                .slots
                .lock()
                .map(|s| s[ticket.provider.index()].generation == ticket.generation)
                .unwrap_or(false)
    }

    fn claim(&self, ticket: &Ticket, action: Action) -> Result<(), Error> {
        if !Arc::ptr_eq(&self.owner, &ticket.owner) {
            return Err(Error::Stale);
        }
        if ticket.action != action {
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

    fn current(ticket: &Ticket, slots: &[Slot; 2]) -> Result<(), Error> {
        if slots[ticket.provider.index()].generation == ticket.generation {
            Ok(())
        } else {
            Err(Error::Stale)
        }
    }

    fn validate(key: &str) -> Result<&str, Error> {
        let key = command_code::normalize_key(key).map_err(|_| Error::InvalidKey)?;
        if key.len() > MAX_BLOB_BYTES - MAGIC.len() {
            return Err(Error::InvalidKey);
        }
        Ok(key)
    }

    fn verify(&self, provider: Provider, key: &str) -> Result<(), Error> {
        let transport = FixedTransport {
            inner: &self.transport,
            provider,
        };
        let result = match provider {
            Provider::CommandCode => {
                command_code::fetch_with_key(&transport, "https://api.commandcode.ai", key)
            }
            Provider::OpenCode => opencode::fetch_with_key(&transport, key),
        };
        result.map(|_| ()).map_err(|_| Error::VerificationFailed)
    }

    /// Verify candidate first, then make exactly one write; no delete, rollback or old-key read.
    pub fn connect(&self, ticket: &Ticket, key: String) -> Result<(), Error> {
        let key = Zeroizing::new(key);
        self.claim(ticket, Action::Connect)?;
        let key = Self::validate(&key)?;
        let verified = self.verify(ticket.provider, key);
        let slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
        Self::current(ticket, &slots)?;
        verified?;
        self.store
            .save(target(ticket.provider), key)
            .map_err(|e| match e {
                WriteError::InvalidInput => Error::InvalidKey,
                WriteError::Indeterminate => Error::Indeterminate,
            })
    }

    pub fn verify_saved(&self, ticket: &Ticket) -> Result<(), Error> {
        self.claim(ticket, Action::VerifySaved)?;
        let saved = {
            let slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
            Self::current(ticket, &slots)?;
            self.store
                .load(target(ticket.provider))
                .map_err(|_| Error::StorageFailed)?
        };
        let saved = saved.ok_or(Error::NoCredential)?;
        let key = Self::validate(&saved)?;
        let verified = self.verify(ticket.provider, key);
        let slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
        Self::current(ticket, &slots)?;
        verified
    }

    /// A native failure is indeterminate, including a not-found delete.
    pub fn disconnect(&self, ticket: &Ticket) -> Result<(), Error> {
        self.claim(ticket, Action::Disconnect)?;
        let slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
        Self::current(ticket, &slots)?;
        self.store
            .delete(target(ticket.provider))
            .map_err(|_| Error::Indeterminate)
    }

    /// Presence only: not proof that the current value is the attempted credential.
    pub fn inspect(&self, ticket: &Ticket) -> Result<bool, Error> {
        self.claim(ticket, Action::Inspect)?;
        let slots = self.slots.lock().map_err(|_| Error::Unavailable)?;
        Self::current(ticket, &slots)?;
        self.store
            .load(target(ticket.provider))
            .map(|v| v.is_some())
            .map_err(|_| Error::StorageFailed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    struct Counter(AtomicUsize);
    impl Transport for Counter {
        fn get(&self, _: Request<'_>) -> Result<Response, ProviderError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Response {
                status: 200,
                body: "{}".into(),
            })
        }
    }
    #[test]
    fn endpoint_filter_refuses_rewrites_and_malformed_queries_before_transport() {
        let inner = Counter(AtomicUsize::new(0));
        let t = FixedTransport {
            inner: &inner,
            provider: Provider::CommandCode,
        };
        for (url, allowed) in [
            ("https://api.commandcode.ai/alpha/whoami?limits=1", true),
            (
                "https://api.commandcode.ai/alpha/billing/credits?orgId=test%2Forg",
                true,
            ),
            (
                "https://api.commandcode.ai/alpha/billing/subscriptions",
                true,
            ),
            (
                "https://api.commandcode.ai.evil/alpha/whoami?limits=1",
                false,
            ),
            ("http://api.commandcode.ai/alpha/whoami?limits=1", false),
            (
                "https://api.commandcode.ai/alpha/billing/credits?orgId=x&redirect=evil",
                false,
            ),
            (
                "https://api.commandcode.ai/alpha/billing/credits?orgId=%0",
                false,
            ),
            ("https://opencode.ai/zen/go/v1/usage", false),
        ] {
            let r = Request {
                url,
                bearer: "synthetic",
                user_agent: None,
                originator: None,
                account_id: None,
                timeout: Duration::from_secs(1),
            };
            assert_eq!(t.get(r).is_ok(), allowed);
        }
        assert_eq!(inner.0.load(Ordering::SeqCst), 3);
    }
}

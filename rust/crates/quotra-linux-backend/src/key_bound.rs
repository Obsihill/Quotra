//! Bind each provider invocation to the key selected by the outer continuity check.
use crate::{KEY_CHANGED, KEY_MISSING, KEY_UNAVAILABLE};
use quotra_provider_sources::{ProviderSource, SharedStore, SharedTransport};
use quotra_providers::{auth::{CredentialStore, COMMAND_CODE_RESOURCE, OPENCODE_RESOURCE}, http::{Request, Response, Transport}, ProviderError, ProviderSnapshot};
use quotra_runtime::{CancellationToken, FetchError, UsageSource};
use std::sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

// A bounded display lifetime limits, but does not eliminate, unobserved switches.
const DISPLAY_LIFETIME: Duration = Duration::from_secs(120);

#[derive(Clone, Copy)]
pub(crate) enum Kind { CommandCode, OpenCode }
impl Kind {
    fn resource(self) -> &'static str {
        match self { Self::CommandCode => COMMAND_CODE_RESOURCE, Self::OpenCode => OPENCODE_RESOURCE }
    }
}

// Only this exact resource can be read, and no mutation is possible. ProviderSource
// may create its own copies, which upstream does not promise to zeroize.
struct BoundStore { resource: &'static str, key: Zeroizing<String> }
impl CredentialStore for BoundStore {
    fn load(&self, resource: &str) -> Result<Option<String>, ProviderError> {
        if resource != self.resource { return Err(ProviderError("unexpected credential resource".into())); }
        Ok(Some(self.key.to_string()))
    }
    fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> { Err(ProviderError("read-only store".into())) }
    fn delete(&self, _: &str) -> Result<(), ProviderError> { Err(ProviderError("read-only store".into())) }
}
// The worker owns its transport across every HTTP call. Keep the same lifetime
// sentinel there too, independent of when a provider drops its store field.
struct BoundTransport { inner: SharedTransport, _binding: Arc<BoundStore> }
impl Transport for BoundTransport {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> { self.inner.get(request) }
}

#[derive(Default)]
struct State {
    history: crate::forecast::History,

    previous: Option<Zeroizing<String>>,
    // A ProviderSource can return on timeout/cancellation while its worker still
    // owns this store. Do not start a new source until that worker releases it.
    worker_store: Weak<BoundStore>,
    epoch: u64,
    published: Option<(String, Instant)>,
}
impl State {
    fn invalidate(&mut self) {
        self.published = None;
        self.epoch = self.epoch.saturating_add(1);
    }
}
struct Busy<'a>(&'a AtomicBool);
impl Drop for Busy<'_> { fn drop(&mut self) { self.0.store(false, Ordering::Release); } }

pub(crate) struct CheckedKey {
    http: SharedTransport,
    store: SharedStore,
    kind: Kind,
    busy: AtomicBool,
    state: Mutex<State>,
    #[cfg(test)] timeout: Option<Duration>,
}
impl CheckedKey {
    pub(crate) fn forecast(&self, note: &str, row: &crate::Row, at: chrono::DateTime<chrono::Utc>) -> crate::Forecast {
        let Ok(mut state) = self.state.try_lock() else { return crate::Forecast::Unavailable; };
        if state.published.as_ref().is_some_and(|(id,time)| id==note && time.elapsed()<DISPLAY_LIFETIME) {
            state.history.update(row, at, chrono::Utc::now())
        } else { crate::Forecast::Unavailable }
    }

    pub(crate) fn new(http: SharedTransport, store: SharedStore, kind: Kind) -> Self {
        Self { http, store, kind, busy: AtomicBool::new(false), state: Mutex::new(State::default()), #[cfg(test)] timeout: None }
    }
    #[cfg(test)]
    pub(crate) fn with_timeout_for_test(mut self, timeout: Duration) -> Self { self.timeout = Some(timeout); self }
    fn read(&self) -> Result<Zeroizing<String>, &'static str> {
        match self.store.load(self.kind.resource()) {
            Ok(Some(key)) if !key.trim().is_empty() => Ok(Zeroizing::new(key)),
            Ok(_) => Err(KEY_MISSING),
            Err(_) => Err(KEY_UNAVAILABLE),
        }
    }
    pub(crate) fn invalidate(&self) {
        if let Ok(mut state) = self.state.lock() { state.invalidate(); }
    }
    // No Secret Service call or blocking lock on the UI thread. A marker belongs
    // to one completion, never to the latest credential in general.
    pub(crate) fn visible(&self, note: &str) -> bool {
        self.state.try_lock().ok().is_some_and(|state| {
            state.published.as_ref().is_some_and(|(marker, at)| {
                marker == note && at.elapsed() < DISPLAY_LIFETIME
            })
        })
    }
    #[cfg(test)]
    pub(crate) fn expire_for_test(&self) {
        if let Some((_, at)) = self.state.lock().unwrap().published.as_mut() {
            *at = Instant::now() - DISPLAY_LIFETIME;
        }
    }
    #[cfg(test)]
    pub(crate) fn busy_for_test(&self) -> (bool, bool) {
        (self.busy.load(Ordering::Acquire), self.state.lock().unwrap().worker_store.upgrade().is_some())
    }
}
impl UsageSource for CheckedKey {
    fn fetch(&self, cancel: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
        if cancel.is_cancelled() { return Err(FetchError::Failed("cancelled".into())); }
        if self.busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return Err(FetchError::Failed("previous provider fetch is still running".into()));
        }
        let _busy = Busy(&self.busy);
        {
            let state = self.state.lock().map_err(|_| FetchError::NotConnected(KEY_UNAVAILABLE.into()))?;
            if state.worker_store.upgrade().is_some() {
                return Err(FetchError::Failed("previous provider fetch is still running".into()));
            }
        }
        let before = match self.read() {
            Ok(key) => key,
            Err(reason) => {
                let mut state = self.state.lock().map_err(|_| FetchError::NotConnected(KEY_UNAVAILABLE.into()))?;
                state.history = Default::default(); state.invalidate(); state.previous = None;
                return Err(FetchError::NotConnected(reason.into()));
            }
        };
        if cancel.is_cancelled() { return Err(FetchError::Failed("cancelled".into())); }
        let bound = Arc::new(BoundStore { resource: self.kind.resource(), key: Zeroizing::new(before.to_string()) });
        let epoch = {
            let mut state = self.state.lock().map_err(|_| FetchError::NotConnected(KEY_UNAVAILABLE.into()))?;
            if state.previous.as_ref().is_some_and(|key| key.as_str() != before.as_str()) {
                state.history = Default::default(); state.invalidate(); state.previous = Some(before);
                return Err(FetchError::NotConnected(KEY_CHANGED.into()));
            }
            state.previous = Some(Zeroizing::new(before.to_string()));
            state.worker_store = Arc::downgrade(&bound);
            state.epoch
        };
        let transport = Arc::new(BoundTransport { inner: self.http.clone(), _binding: bound.clone() });
        let source = match self.kind {
            Kind::CommandCode => ProviderSource::command_code(transport, bound),
            Kind::OpenCode => ProviderSource::opencode_go(transport, bound),
        };
        #[cfg(test)]
        let source = if let Some(timeout) = self.timeout { source.with_timeout(timeout).unwrap() } else { source };
        let result = source.fetch(cancel);
        drop(source);
        if cancel.is_cancelled() { return Err(FetchError::Failed("cancelled".into())); }
        let after = self.read();
        if cancel.is_cancelled() { return Err(FetchError::Failed("cancelled".into())); }
        let mut state = self.state.lock().map_err(|_| FetchError::NotConnected(KEY_UNAVAILABLE.into()))?;
        if state.epoch != epoch { return Err(FetchError::NotConnected(KEY_CHANGED.into())); }
        match after {
            Ok(key) if key.as_str() == before.as_str() => (),
            Ok(key) => { state.history = Default::default(); state.invalidate(); state.previous = Some(key); return Err(FetchError::NotConnected(KEY_CHANGED.into())); }
            Err(reason) => { state.history = Default::default(); state.invalidate(); state.previous = None; return Err(FetchError::NotConnected(reason.into())); }
        }
        match result {
            Ok(mut snapshot) => {
                let Some(next) = state.epoch.checked_add(1) else {
                    state.published = None;
                    return Err(FetchError::NotConnected(KEY_UNAVAILABLE.into()));
                };
                state.epoch = next;
                let marker = format!("quotra-key-observation-{next}");
                state.published = Some((marker.clone(), Instant::now()));
                snapshot.note = Some(marker);
                snapshot.history_key = None;
                Ok(snapshot)
            }
            // A disconnect clears even retained copies of the preceding observation.
            Err(error @ FetchError::NotConnected(_)) => { state.invalidate(); Err(error) }
            // Preserve the previous completion marker for same-key stale failures.
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bound_store_is_read_only_and_resource_specific() {
        let store = BoundStore { resource: OPENCODE_RESOURCE, key: Zeroizing::new("synthetic-key".into()) };
        assert_eq!(store.load(OPENCODE_RESOURCE).unwrap().as_deref(), Some("synthetic-key"));
        assert!(!store.load(COMMAND_CODE_RESOURCE).unwrap_err().0.contains("synthetic-key"));
        assert!(store.save(OPENCODE_RESOURCE, "other").is_err());
        assert!(store.delete(OPENCODE_RESOURCE).is_err());
        assert_eq!(store.load(OPENCODE_RESOURCE).unwrap().as_deref(), Some("synthetic-key"));
    }
}

//! Codex quota is accepted only through a concrete, locally observed auth file.
use crate::{CODEX_FAILED, KEY_CHANGED, KEY_MISSING, KEY_UNAVAILABLE};
use chrono::Utc;
use quotra_provider_sources::SharedTransport;
use quotra_providers::{codex, http::{Request, Response, Transport}, ProviderError, ProviderSnapshot};
use quotra_runtime::{CancellationToken, FetchError, UsageSource};
use std::{fs::OpenOptions, io::Read, path::PathBuf, sync::{Arc, Mutex}};
use zeroize::Zeroizing;

const MAX_AUTH_BYTES: u64 = 65536;
type PathDiscovery = Arc<dyn Fn() -> Result<PathBuf, ()> + Send + Sync>;

struct Binding { path: PathBuf, credential: codex::Credential }
impl PartialEq for Binding {
    fn eq(&self, other: &Self) -> bool { self.path == other.path && self.credential == other.credential }
}
fn read_binding(discover: &PathDiscovery) -> Result<Arc<Binding>, &'static str> {
    let path = discover().map_err(|_| KEY_UNAVAILABLE)?;
    let mut options = OpenOptions::new();
    options.read(true);
    // Avoid waiting indefinitely on a FIFO masquerading as an auth file.
    #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; options.custom_flags(libc::O_NONBLOCK); }
    let file = options.open(&path).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { KEY_MISSING } else { KEY_UNAVAILABLE })?;
    let metadata = file.metadata().map_err(|_| KEY_UNAVAILABLE)?;
    if !metadata.is_file() || metadata.len() > MAX_AUTH_BYTES { return Err(KEY_UNAVAILABLE); }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_AUTH_BYTES + 1).read_to_end(&mut bytes).map_err(|_| KEY_UNAVAILABLE)?;
    if bytes.len() as u64 > MAX_AUTH_BYTES { return Err(KEY_UNAVAILABLE); }
    let text = std::str::from_utf8(&bytes).map_err(|_| KEY_UNAVAILABLE)?;
    // An account header is necessary to make the request's account selection
    // explicit. It is not proof that the bearer, header and response agree.
    let json: serde_json::Value = serde_json::from_str(text).map_err(|_| KEY_UNAVAILABLE)?;
    if json.get("auth_mode").is_some_and(|mode| mode.as_str() != Some("chatgpt")) { return Err(KEY_UNAVAILABLE); }
    let account = json.pointer("/tokens/account_id").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).ok_or(KEY_UNAVAILABLE)?;
    if account.len() > 1024 { return Err(KEY_UNAVAILABLE); }
    let credential = codex::Credential::from_json(text).map_err(|_| KEY_UNAVAILABLE)?.ok_or(KEY_MISSING)?;
    Ok(Arc::new(Binding { path, credential }))
}

#[derive(Default)]
struct State {
    history: crate::forecast::History,
    previous: Option<Arc<Binding>>,
    epoch: u64,
    published: Option<String>,
}
impl State {
    fn invalidate(&mut self) { self.published = None; self.epoch = self.epoch.saturating_add(1); }
}
pub(crate) struct BoundCodex { http: SharedTransport, discover: PathDiscovery, state: Mutex<State> }
#[derive(PartialEq, Eq)]
pub(crate) enum Visibility { Valid, Changed, Waiting }
impl BoundCodex {
    pub(crate) fn forecast(&self, note: &str, row: &crate::Row, at: chrono::DateTime<chrono::Utc>) -> crate::Forecast {
        let Ok(mut state) = self.state.try_lock() else { return crate::Forecast::Unavailable; };
        if state.published.as_deref() == Some(note) {
            state.history.update(row, at, chrono::Utc::now())
        } else { crate::Forecast::Unavailable }
    }

    pub(crate) fn system(http: SharedTransport) -> Self {
        Self::with_path(http, Arc::new(|| codex::auth_path().map_err(|_| ())))
    }
    pub(crate) fn with_path(http: SharedTransport, discover: PathDiscovery) -> Self {
        Self { http, discover, state: Mutex::new(State::default()) }
    }
    pub(crate) fn invalidate(&self) {
        if let Ok(mut state) = self.state.lock() { state.invalidate(); }
    }
    // Called only when coordinator has a quota value. Never bless a different
    // completion merely because another fetch has already installed its binding.
    pub(crate) fn visibility(&self, note: &str) -> Visibility {
        let current = read_binding(&self.discover);
        let Ok(mut state) = self.state.lock() else { return Visibility::Waiting; };
        if !matches!((&state.previous, &current), (Some(old), Ok(now)) if old.as_ref() == now.as_ref()) {
            state.invalidate();
            state.history = Default::default();
            state.previous = current.ok();
            return Visibility::Changed;
        }
        if state.published.as_deref() == Some(note) { Visibility::Valid } else { Visibility::Waiting }
    }
}
struct CancelHttp<'a> { inner: &'a dyn Transport, cancel: &'a CancellationToken }
impl Transport for CancelHttp<'_> {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        if self.cancel.is_cancelled() { return Err(ProviderError("cancelled".into())); }
        self.inner.get(request)
    }
}
impl UsageSource for BoundCodex {
    fn fetch(&self, cancel: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
        if cancel.is_cancelled() { return Err(FetchError::Failed("cancelled".into())); }
        let before = match read_binding(&self.discover) {
            Ok(value) => value,
            Err(reason) => {
                let mut state = self.state.lock().map_err(|_| FetchError::NotConnected(KEY_UNAVAILABLE.into()))?;
                state.history = Default::default(); state.invalidate(); state.previous = None;
                return Err(FetchError::NotConnected(reason.into()));
            }
        };
        let epoch = {
            let mut state = self.state.lock().map_err(|_| FetchError::NotConnected(KEY_UNAVAILABLE.into()))?;
            if state.previous.as_ref().is_some_and(|old| old.as_ref() != before.as_ref()) {
                state.history = Default::default(); state.invalidate(); state.previous = Some(before);
                return Err(FetchError::NotConnected(KEY_CHANGED.into()));
            }
            state.previous = Some(before.clone());
            state.epoch
        };
        if cancel.is_cancelled() { return Err(FetchError::Failed("cancelled".into())); }
        let now = Utc::now();
        let response = codex::fetch_http_with_credential(&CancelHttp { inner: self.http.as_ref(), cancel }, codex::DEFAULT_HOST, &before.credential, now);
        if cancel.is_cancelled() { return Err(FetchError::Failed("cancelled".into())); }
        let after = read_binding(&self.discover);
        if cancel.is_cancelled() { return Err(FetchError::Failed("cancelled".into())); }
        let mut state = self.state.lock().map_err(|_| FetchError::NotConnected(KEY_UNAVAILABLE.into()))?;
        if state.epoch != epoch { return Err(FetchError::NotConnected(KEY_CHANGED.into())); }
        if !matches!(&after, Ok(current) if current.as_ref() == before.as_ref()) {
            state.history = Default::default(); state.invalidate(); state.previous = after.ok();
            return Err(FetchError::NotConnected(KEY_CHANGED.into()));
        }
        let Some(usage) = response.usage.filter(|_| response.status == codex::FetchStatus::Ok) else {
            state.invalidate();
            return Err(FetchError::NotConnected(CODEX_FAILED.into()));
        };
        // Never reuse an observation marker, including on overflow.
        let Some(next) = state.epoch.checked_add(1) else {
            state.published = None;
            return Err(FetchError::NotConnected(KEY_UNAVAILABLE.into()));
        };
        state.epoch = next;
        let note = format!("quotra-codex-observation-{next}");
        state.published = Some(note.clone());
        let mut snapshot = usage.snapshot(now, &note);
        // Usage can override its note when limit_reached; this is internal only.
        snapshot.note = Some(note);
        snapshot.history_key = None;
        Ok(snapshot)
    }
}

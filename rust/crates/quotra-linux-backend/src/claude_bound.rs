//! Desktop usage history with a Claude Code OAuth fallback. Statusline samples are never opened by this module.
use crate::KEY_CHANGED;
use quotra_claude::{
    credential_file::{CredentialPathProvider, FileCredentialSource, SystemPaths},
    oauth::Credential,
    usage::{CredentialSource, HttpsUsageTransport},
    Error,
};
use quotra_claude_source::ClaudeSource;
use quotra_providers::ProviderSnapshot;
use quotra_runtime::{CancellationToken, FetchError, UsageSource};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const DISPLAY_LIFETIME: Duration = Duration::from_secs(120);
pub(crate) const UNAVAILABLE: &str = "Claude source unavailable";
pub(crate) const MISSING_CREDENTIAL: &str = "Claude OAuth credential missing";
const UNVERIFIED_FAILURE: &str = "Claude usage fetch failed; credential continuity unverified";
const MISSING_LOGIN: &str = "Claude Code login missing or rejected";
const INVALID_CREDENTIAL: &str = "Claude credential format is invalid";
const UNSAFE_CREDENTIAL: &str = "Claude credential file is unsafe or unreadable";
type Discover = Arc<dyn Fn() -> Result<PathBuf, Error> + Send + Sync>;

#[derive(PartialEq, Eq)]
struct Observation {
    path: PathBuf,
    fingerprint: String,
    plan: Option<String>,
    scope: bool,
}
#[derive(Clone, Copy)]
enum ReadFailure {
    Missing,
    Invalid,
    Unsafe,
}
impl ReadFailure {
    fn matches(self, error: &FetchError) -> bool {
        match (self, error) {
            (Self::Missing, FetchError::NotConnected(message)) => message == MISSING_LOGIN,
            (Self::Invalid, FetchError::Failed(message)) => message == INVALID_CREDENTIAL,
            (Self::Unsafe, FetchError::Failed(message)) => message == UNSAFE_CREDENTIAL,
            _ => false,
        }
    }
}
#[derive(Default)]
struct State {
    history: crate::forecast::History,
    desktop_org: Option<String>,

    previous: Option<Observation>,
    epoch: u64,
    published: Option<(String, Instant)>,
    read_failure: Option<ReadFailure>,
    read_success: bool,
}
impl State {
    fn invalidate(&mut self) {
        self.published = None;
        self.epoch = self.epoch.saturating_add(1);
    }
    fn begin(&mut self) -> Result<u64, FetchError> {
        self.published = None;
        self.read_failure = None;
        self.read_success = false;
        self.epoch = self
            .epoch
            .checked_add(1)
            .ok_or_else(|| FetchError::NotConnected(UNAVAILABLE.into()))?;
        Ok(self.epoch)
    }
    fn observe(&mut self, observation: Observation) -> Result<(), Error> {
        let changed = self
            .previous
            .as_ref()
            .is_some_and(|old| *old != observation);
        self.previous = Some(observation);
        if changed {
            self.history = Default::default();
            self.invalidate();
            return Err(Error::AccountChanged);
        }
        Ok(())
    }
    fn failed_read(&mut self, error: &Error) {
        self.history = Default::default();
        self.previous = None;
        self.published = None;
        self.read_failure = match error {
            Error::NotConnected => Some(ReadFailure::Missing),
            Error::InvalidCredential => Some(ReadFailure::Invalid),
            Error::UnsafeCredentialFile => Some(ReadFailure::Unsafe),
            _ => None,
        };
    }
    fn finish(
        &mut self,
        epoch: u64,
        result: Result<ProviderSnapshot, FetchError>,
    ) -> Result<ProviderSnapshot, FetchError> {
        if self.epoch != epoch {
            return Err(FetchError::NotConnected(KEY_CHANGED.into()));
        }
        let mut snapshot = match result {
            Ok(snapshot) => snapshot,
            // Only an observed local read failure before any successful read
            // is attributable to this attempt. HTTP errors and backoff do not
            // get the upstream successful-response credential recheck.
            Err(error)
                if !self.read_success
                    && self.read_failure.is_some_and(|failure| failure.matches(&error)) =>
            {
                return Err(if matches!(self.read_failure, Some(ReadFailure::Missing)) {
                    FetchError::NotConnected(MISSING_CREDENTIAL.into())
                } else {
                    error
                });
            }
            Err(FetchError::NotConnected(message)) if message == UNAVAILABLE => {
                return Err(FetchError::NotConnected(message));
            }
            Err(_) => return Err(FetchError::Failed(UNVERIFIED_FAILURE.into())),
        };
        let kind = if self.desktop_org.is_some() { "desktop" } else { "claude" };
        let marker = format!("quotra-{kind}-observation-{epoch}");
        self.published = Some((marker.clone(), Instant::now()));
        snapshot.note = Some(marker);
        snapshot.history_key = None;
        Ok(snapshot)
    }
}

// FileCredentialSource resolves twice and rejects a path change during the read.
// These paths and fingerprints are sensitive; never expose them in UI or logs.
struct TrackingPaths {
    discover: Discover,
    last: Arc<Mutex<Option<PathBuf>>>,
}
impl CredentialPathProvider for TrackingPaths {
    fn credential_path(&mut self) -> Result<PathBuf, Error> {
        let path = (self.discover)()?;
        *self.last.lock().map_err(|_| Error::UnsafeCredentialFile)? = Some(path.clone());
        Ok(path)
    }
}
struct MonitoredCredentials {
    file: FileCredentialSource<TrackingPaths>,
    last: Arc<Mutex<Option<PathBuf>>>,
    state: Arc<Mutex<State>>,
}
impl MonitoredCredentials {
    fn new(discover: Discover, state: Arc<Mutex<State>>) -> Self {
        let last = Arc::new(Mutex::new(None));
        Self {
            file: FileCredentialSource::new(TrackingPaths {
                discover,
                last: last.clone(),
            }),
            last,
            state,
        }
    }
}
impl CredentialSource for MonitoredCredentials {
    fn read_credential(&mut self) -> Result<Credential, Error> {
        *self.last.lock().map_err(|_| Error::UnsafeCredentialFile)? = None;
        let read = self.file.read_credential().and_then(|credential| {
            let path = self
                .last
                .lock()
                .map_err(|_| Error::UnsafeCredentialFile)?
                .take()
                .ok_or(Error::UnsafeCredentialFile)?;
            Ok((path, credential))
        });
        let mut state = self.state.lock().map_err(|_| Error::UnsafeCredentialFile)?;
        match read {
            Ok((path, credential)) => {
                state.read_success = true;
                state.read_failure = None;
                state.observe(Observation {
                    path,
                    fingerprint: credential.fingerprint().to_owned(),
                    plan: credential.plan.clone(),
                    scope: credential.has_usage_scope,
                })?;
                Ok(credential)
            }
            Err(error) => {
                state.failed_read(&error);
                Err(error)
            }
        }
    }
}

struct Busy(Arc<AtomicBool>);
impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
struct Job {
    epoch: u64,
    cancel: CancellationToken,
    reply: mpsc::SyncSender<Result<ProviderSnapshot, FetchError>>,
    _busy: Busy,
}
type Factory =
    Box<dyn FnOnce(Arc<Mutex<State>>) -> Result<Box<dyn UsageSource>, FetchError> + Send>;
pub(crate) struct BoundClaude {
    sender: Mutex<Option<mpsc::Sender<Job>>>,
    state: Arc<Mutex<State>>,
    busy: Arc<AtomicBool>,
}
impl BoundClaude {
    pub(crate) fn forecast(&self, note: &str, row: &crate::Row, at: chrono::DateTime<chrono::Utc>) -> crate::Forecast {
        let Ok(mut state) = self.state.try_lock() else { return crate::Forecast::Unavailable; };
        if state.published.as_ref().is_some_and(|(id,time)| id==note && time.elapsed()<DISPLAY_LIFETIME) {
            state.history.update(row, at, chrono::Utc::now())
        } else { crate::Forecast::Unavailable }
    }

    #[cfg(test)]
    pub(crate) fn unavailable_for_test() -> Self {
        Self::spawn(Box::new(|_| {
            Err(FetchError::NotConnected(UNAVAILABLE.into()))
        }))
        .unwrap()
    }
    pub(crate) fn system() -> Result<Self, String> {
        let discover: Discover = Arc::new(|| SystemPaths.credential_path());
        Self::spawn_with_desktop(crate::claude_desktop::path(), Box::new(move |state| {
            let credentials = MonitoredCredentials::new(discover, state);
            let transport = HttpsUsageTransport::new()
                .map_err(|_| FetchError::NotConnected(UNAVAILABLE.into()))?;
            Ok(Box::new(ClaudeSource::with_adapters(
                credentials,
                transport,
            )))
        }))
    }
    #[cfg(test)]
    fn spawn(factory: Factory) -> Result<Self, String> {
        Self::spawn_with_desktop(None, factory)
    }
    fn spawn_with_desktop(path: Option<PathBuf>, factory: Factory) -> Result<Self, String> {
        let state = Arc::new(Mutex::new(State::default()));
        let worker_state = state.clone();
        let (sender, receiver) = mpsc::channel::<Job>();
        // The blocking reqwest client is both constructed and dropped here, not
        // on the UI thread. Do not replace this worker on cancellation or failure.
        thread::Builder::new()
            .name("quotra-claude-owner".into())
            .spawn(move || {
                let source = factory(worker_state.clone()).ok();
                while let Ok(job) = receiver.recv() {
                    let current = worker_state
                        .lock()
                        .ok()
                        .is_some_and(|s| s.epoch == job.epoch);
                    let desktop = if current && !job.cancel.is_cancelled() {
                        path.as_deref().and_then(crate::claude_desktop::read)
                    } else { None };
                    let org = desktop.as_ref().map(|(id, _)| id.clone());
                    let result = if !current || job.cancel.is_cancelled() {
                        Err(FetchError::NotConnected(KEY_CHANGED.into()))
                    } else if let Some((_, snapshot)) = desktop {
                        Ok(snapshot)
                    } else if let Some(source) = &source {
                        source.fetch(&job.cancel)
                    } else {
                        Err(FetchError::NotConnected(UNAVAILABLE.into()))
                    };
                    let result = if job.cancel.is_cancelled() {
                        Err(FetchError::Failed("cancelled".into()))
                    } else {
                        worker_state
                            .lock()
                            .map_err(|_| FetchError::NotConnected(UNAVAILABLE.into()))
                            .and_then(|mut s| {
                                if s.epoch == job.epoch && s.desktop_org != org {
                                    s.history = Default::default();
                                    s.desktop_org = org;
                                }
                                s.finish(job.epoch, result)
                            })
                    };
                    drop(job._busy);
                    let _ = job.reply.send(result);
                }
            })
            .map_err(|_| "Claude worker initialization failed".to_string())?;
        Ok(Self {
            sender: Mutex::new(Some(sender)),
            state,
            busy: Arc::new(AtomicBool::new(false)),
        })
    }
    pub(crate) fn invalidate(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.invalidate();
        }
    }
    pub(crate) fn close(&self) {
        self.invalidate();
        if let Ok(mut sender) = self.sender.lock() {
            *sender = None;
        }
    }
    pub(crate) fn visible(&self, marker: &str) -> bool {
        self.state.try_lock().ok().is_some_and(|s| {
            s.published
                .as_ref()
                .is_some_and(|(note, at)| note == marker && at.elapsed() < DISPLAY_LIFETIME)
        })
    }
    #[cfg(test)]
    fn expire_for_test(&self) {
        if let Some((_, at)) = self.state.lock().unwrap().published.as_mut() {
            *at = Instant::now() - DISPLAY_LIFETIME;
        }
    }
}
impl UsageSource for BoundClaude {
    fn fetch(&self, cancel: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
        if cancel.is_cancelled() {
            return Err(FetchError::Failed("cancelled".into()));
        }
        if self
            .busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(FetchError::Failed("Claude query busy".into()));
        }
        let busy = Busy(self.busy.clone());
        let epoch = self
            .state
            .lock()
            .map_err(|_| FetchError::NotConnected(UNAVAILABLE.into()))?
            .begin()?;
        let (reply, receive) = mpsc::sync_channel(1);
        let job = Job {
            epoch,
            cancel: cancel.clone(),
            reply,
            _busy: busy,
        };
        let sender = self
            .sender
            .lock()
            .map_err(|_| FetchError::NotConnected(UNAVAILABLE.into()))?;
        sender
            .as_ref()
            .ok_or_else(|| FetchError::NotConnected(UNAVAILABLE.into()))?
            .send(job)
            .map_err(|_| FetchError::NotConnected(UNAVAILABLE.into()))?;
        drop(sender);
        loop {
            if cancel.is_cancelled() {
                return Err(FetchError::Failed("cancelled".into()));
            }
            match receive.recv_timeout(Duration::from_millis(20)) {
                Ok(result) => {
                    return if cancel.is_cancelled() {
                        Err(FetchError::Failed("cancelled".into()))
                    } else {
                        result
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(FetchError::NotConnected(UNAVAILABLE.into()))
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "claude_tests.rs"]
mod tests;

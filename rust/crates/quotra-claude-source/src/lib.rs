//! Opt-in, read-only Claude Code OAuth adapter for the Quotra runtime.
//! See the README for cancellation, identity and publication limitations.
use quotra_claude::{
    credential_file::{FileCredentialSource, SystemPaths},
    oauth::Credential,
    usage::{
        self, CredentialSource, HttpsUsageTransport, UsageBackoff, UsageResponse, UsageTransport,
    },
    Error,
};
use quotra_providers::{ProviderSnapshot, WindowUsage};
use quotra_runtime::{CancellationToken, FetchError, UsageSource};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CANCEL_POLL: Duration = Duration::from_millis(20);
const CANCELLED: &str = "Claude usage query cancelled";
const BUSY: &str = "Previous Claude usage query is still running";

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
struct State<S, T> {
    credentials: S,
    transport: T,
    backoff: UsageBackoff,
}

/// A single serialized checked query stream. Clones share the backoff and busy gate.
/// `with_adapters` is the explicit injection boundary; supplied adapters must be trusted.
pub struct ClaudeSource<S, T> {
    state: Arc<Mutex<State<S, T>>>,
    busy: Arc<AtomicBool>,
    clock: Clock,
}
impl<S, T> Clone for ClaudeSource<S, T> {
    fn clone(&self) -> Self {
        Self {
            state: self.state.clone(),
            busy: self.busy.clone(),
            clock: self.clock.clone(),
        }
    }
}
impl ClaudeSource<FileCredentialSource<SystemPaths>, HttpsUsageTransport> {
    /// Inert system discovery and HTTPS client; only `fetch` reads credentials or sends HTTP.
    /// Use only on a blocking thread, including when this value is dropped.
    pub fn system() -> Result<Self, FetchError> {
        Ok(Self::with_adapters(
            FileCredentialSource::new(SystemPaths),
            HttpsUsageTransport::new().map_err(classify)?,
        ))
    }
}
impl<S, T> ClaudeSource<S, T> {
    pub fn with_adapters(credentials: S, transport: T) -> Self {
        Self::with_clock(credentials, transport, || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
                .unwrap_or(0)
        })
    }
    /// Inject wall-clock Unix seconds for deterministic offline tests. Time must not jump backward.
    pub fn with_clock(
        credentials: S,
        transport: T,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                credentials,
                transport,
                backoff: UsageBackoff::default(),
            })),
            busy: Arc::new(AtomicBool::new(false)),
            clock: Arc::new(clock),
        }
    }
}

struct Gate(Arc<AtomicBool>);
impl Drop for Gate {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

// Poll before each operation. Never discard a response after it arrives: a 429
// must reach UsageBackoff even if cancellation happened during the request.
struct CheckedCredentials<'a, S, C> {
    inner: &'a mut S,
    cancelled: &'a C,
}
impl<S: CredentialSource, C: Fn() -> bool> CredentialSource for CheckedCredentials<'_, S, C> {
    fn read_credential(&mut self) -> Result<Credential, Error> {
        if (self.cancelled)() {
            return Err(Error::Network);
        }
        self.inner.read_credential()
    }
}
struct CheckedTransport<'a, T, C> {
    inner: &'a mut T,
    cancelled: &'a C,
    clock: &'a Clock,
    rate_limit: Option<(i64, Option<String>)>,
}
impl<T: UsageTransport, C: Fn() -> bool> UsageTransport for CheckedTransport<'_, T, C> {
    fn get_usage(&mut self, endpoint: &str, bearer: &str) -> Result<UsageResponse, Error> {
        if (self.cancelled)() {
            return Err(Error::Network);
        }
        let response = self.inner.get_usage(endpoint, bearer)?;
        if response.status == 429 {
            self.rate_limit = Some(((self.clock)(), response.retry_after.clone()));
        }
        Ok(response)
    }
}

fn snapshot(value: usage::Snapshot) -> ProviderSnapshot {
    let window = |w: usage::Window| WindowUsage {
        used: w.used,
        resets_at: w.resets_at,
    };
    ProviderSnapshot {
        primary: Some(window(value.primary)),
        secondary: value.secondary.map(window),
        plan: value.plan,
        note: value.note,
        history_key: Some(value.history_key),
        primary_label: Some(value.primary_label.into()),
        secondary_label: Some(value.secondary_label.into()),
        captured_at: value.captured_at,
    }
}

// Match the original app's disconnected vs ordinary failure transitions. Never
// include injected messages, paths, response bodies, credentials or fingerprints.
fn classify(error: Error) -> FetchError {
    match error {
        Error::NotConnected => {
            FetchError::NotConnected("Claude Code login missing or rejected".into())
        }
        Error::AccountChanged => {
            FetchError::NotConnected("Claude account changed; refresh login".into())
        }
        Error::RefreshDisabled => FetchError::Failed(
            "Claude login requires refresh; automatic refresh is disabled".into(),
        ),
        Error::MissingProfileScope => {
            FetchError::Failed("Claude login lacks user:profile permission".into())
        }
        Error::RateLimited { retry_at } => FetchError::Failed(format!(
            "Claude usage rate limited until Unix time {retry_at}"
        )),
        Error::Forbidden => FetchError::Failed("Claude usage access forbidden (HTTP 403)".into()),
        Error::Http(code) => {
            FetchError::Failed(format!("Claude usage request failed (HTTP {code})"))
        }
        Error::InvalidCredential => {
            FetchError::Failed("Claude credential format is invalid".into())
        }
        Error::UnsafeCredentialFile => {
            FetchError::Failed("Claude credential file is unsafe or unreadable".into())
        }
        Error::InvalidResponse => {
            FetchError::Failed("Claude usage response format is invalid".into())
        }
        Error::Network => FetchError::Failed("Claude usage network request failed".into()),
        _ => FetchError::Failed("Claude usage query failed".into()),
    }
}

impl<S, T> ClaudeSource<S, T>
where
    S: CredentialSource + Send + 'static,
    T: UsageTransport + Send + 'static,
{
    fn run<C>(&self, cancelled: C) -> Result<ProviderSnapshot, FetchError>
    where
        C: Fn() -> bool + Send + Clone + 'static,
    {
        if cancelled() {
            return Err(FetchError::Failed(CANCELLED.into()));
        }
        if self
            .busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(FetchError::Failed(BUSY.into()));
        }
        let gate = Gate(self.busy.clone());
        let state = self.state.clone();
        let clock = self.clock.clone();
        let now = clock();
        let worker_cancel = cancelled.clone();
        let (send, receive) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("quotra-claude-query".into())
            .spawn(move || {
                let _gate = gate;
                let result = match state.lock() {
                    Ok(mut locked) => {
                        let State {
                            credentials,
                            transport,
                            backoff,
                        } = &mut *locked;
                        let mut credentials = CheckedCredentials {
                            inner: credentials,
                            cancelled: &worker_cancel,
                        };
                        let mut transport = CheckedTransport {
                            inner: transport,
                            cancelled: &worker_cancel,
                            clock: &clock,
                            rate_limit: None,
                        };
                        let result = usage::fetch_read_only_checked(
                            &mut credentials,
                            &mut transport,
                            usage::USAGE_ENDPOINT,
                            now,
                            backoff,
                        );
                        // The upstream query's `now` is the poll-start time. A slow read or
                        // request must not consume the server's Retry-After interval.
                        if let Some((received, retry_after)) = transport.rate_limit {
                            Err(classify(
                                backoff.record_429(received, retry_after.as_deref()),
                            ))
                        } else {
                            result.map(snapshot).map_err(classify)
                        }
                    }
                    Err(_) => Err(FetchError::Failed("Claude usage worker unavailable".into())),
                };
                // Release state/gate even if caller has already cancelled.
                drop(_gate);
                let _ = send.send(result);
            });
        if worker.is_err() {
            return Err(FetchError::Failed(
                "Could not start Claude usage worker".into(),
            ));
        }
        loop {
            if cancelled() {
                return Err(FetchError::Failed(CANCELLED.into()));
            }
            match receive.recv_timeout(CANCEL_POLL) {
                Ok(result) => {
                    return if cancelled() {
                        Err(FetchError::Failed(CANCELLED.into()))
                    } else {
                        result
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(FetchError::Failed("Claude usage worker failed".into()))
                }
            }
        }
    }
}
impl<S, T> UsageSource for ClaudeSource<S, T>
where
    S: CredentialSource + Send + 'static,
    T: UsageTransport + Send + 'static,
{
    fn fetch(&self, cancellation: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
        let cancellation = cancellation.clone();
        self.run(move || cancellation.is_cancelled())
    }
}

pub mod fallback;
pub use fallback::StatuslineFallbackSource;

#[cfg(test)]
mod tests;

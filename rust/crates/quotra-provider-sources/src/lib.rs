#![doc = include_str!("../README.md")]
use chrono::{DateTime, Utc};
use quotra_providers::{
    auth::{CredentialStore, COMMAND_CODE_RESOURCE, OPENCODE_RESOURCE},
    codex, command_code,
    http::{self, Request, Response, Transport},
    opencode, ProviderError, ProviderSnapshot,
};
use quotra_runtime::{CancellationToken, FetchError, UsageSource};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

/// Overall source wait, including credential reads, subprocess and all HTTP calls.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(45);
/// Prevent accidental unbounded or excessively long source waits.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_millis(25);

pub type SharedTransport = Arc<dyn Transport + Send + Sync>;
pub type SharedStore = Arc<dyn CredentialStore + Send + Sync>;

/// Explicitly select normal local discovery or one read-only auth.json override.
#[derive(Clone, Debug)]
pub enum CodexAuth {
    Discover,
    AuthFile(PathBuf),
}

/// Injectable Codex process/retrieval boundary. Never put secrets in returned details.
/// The default delegates to `codex::fetch`; this trait also permits offline tests.
pub trait CodexBackend: Send + Sync + 'static {
    fn fetch(
        &self,
        http: &dyn Transport,
        host: &str,
        auth: &CodexAuth,
        now: DateTime<Utc>,
    ) -> codex::FetchResult;
}

/// Original app-server-first discovery and auth.json HTTP fallback.
pub struct DefaultCodexBackend;
struct TransportRef<'a>(&'a dyn Transport);
impl Transport for TransportRef<'_> {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        self.0.get(request)
    }
}
impl CodexBackend for DefaultCodexBackend {
    fn fetch(
        &self,
        http: &dyn Transport,
        host: &str,
        auth: &CodexAuth,
        now: DateTime<Utc>,
    ) -> codex::FetchResult {
        let path: Option<&Path> = match auth {
            CodexAuth::Discover => None,
            CodexAuth::AuthFile(p) => Some(p),
        };
        codex::fetch(&TransportRef(http), host, path, now)
    }
}

#[derive(Clone)]
enum Provider {
    Codex {
        http: SharedTransport,
        host: String,
        auth: CodexAuth,
        backend: Arc<dyn CodexBackend>,
    },
    CommandCode {
        http: SharedTransport,
        store: SharedStore,
        base: String,
        last_key: Arc<Mutex<Option<String>>>,
    },
    OpenCode {
        http: SharedTransport,
        store: SharedStore,
    },
}

/// A source is inert until fetched. Construct one per registration and pass it to
/// `Coordinator`; clones share the same one-in-flight gate.
#[derive(Clone)]
pub struct ProviderSource {
    provider: Provider,
    timeout: Duration,
    busy: Arc<AtomicBool>,
}
impl ProviderSource {
    pub fn codex(http: SharedTransport, auth: CodexAuth) -> Self {
        Self::codex_with_backend(
            http,
            codex::DEFAULT_HOST,
            auth,
            Arc::new(DefaultCodexBackend),
        )
    }
    /// A host override is validated on fetch: only the default or loopback HTTP(S).
    pub fn codex_with_backend(
        http: SharedTransport,
        host: impl Into<String>,
        auth: CodexAuth,
        backend: Arc<dyn CodexBackend>,
    ) -> Self {
        Self::new(Provider::Codex {
            http,
            host: host.into(),
            auth,
            backend,
        })
    }
    pub fn command_code(http: SharedTransport, store: SharedStore) -> Self {
        Self::command_code_with_base(http, store, command_code::DEFAULT_BASE)
    }
    /// Overrides are restricted by the provider to loopback HTTP(S).
    pub fn command_code_with_base(
        http: SharedTransport,
        store: SharedStore,
        base: impl Into<String>,
    ) -> Self {
        Self::new(Provider::CommandCode {
            http,
            store,
            base: base.into(),
            last_key: Arc::new(Mutex::new(None)),
        })
    }
    pub fn opencode_go(http: SharedTransport, store: SharedStore) -> Self {
        Self::new(Provider::OpenCode { http, store })
    }
    fn new(provider: Provider) -> Self {
        Self {
            provider,
            timeout: DEFAULT_TIMEOUT,
            busy: Arc::new(AtomicBool::new(false)),
        }
    }
    /// Set a nonzero wait of at most 120 seconds. Applies to all clones created afterward.
    pub fn with_timeout(mut self, timeout: Duration) -> Result<Self, &'static str> {
        if timeout.is_zero() || timeout > MAX_TIMEOUT {
            return Err("timeout must be > 0 and <= 120 seconds");
        }
        self.timeout = timeout;
        Ok(self)
    }
}

/// Guard further HTTP attempts after the overall deadline or cancellation. It cannot
/// interrupt a `get` already running, including a malicious/injected implementation.
struct GuardedTransport {
    inner: SharedTransport,
    cancel: CancellationToken,
    deadline: Instant,
}
impl Transport for GuardedTransport {
    fn get(&self, mut request: Request<'_>) -> Result<Response, ProviderError> {
        if self.cancel.is_cancelled() {
            return Err(ProviderError("cancelled".into()));
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ProviderError("timeout".into()));
        }
        request.timeout = request.timeout.min(remaining);
        self.inner.get(request)
    }
}
fn failed(message: impl Into<String>) -> FetchError {
    FetchError::Failed(message.into())
}
fn cancelled() -> FetchError {
    failed("provider fetch cancelled")
}

impl Provider {
    fn run(
        self,
        cancel: CancellationToken,
        deadline: Instant,
    ) -> Result<ProviderSnapshot, FetchError> {
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        match self {
            Provider::Codex {
                http,
                host,
                auth,
                backend,
            } => {
                http::validate_base(&host, codex::DEFAULT_HOST)
                    .map_err(|_| failed("Codex 진단 URL은 루프백만 허용합니다."))?;
                let http = GuardedTransport {
                    inner: http,
                    cancel,
                    deadline,
                };
                let r = backend.fetch(&http, &host, &auth, Utc::now());
                // Discard raw_json and untrusted/injected detail and endpoint entirely.
                match (r.status, r.usage) {
                    (codex::FetchStatus::Ok, Some(usage)) => {
                        Ok(usage.snapshot(Utc::now(), "Codex 사용량 조회 성공"))
                    }
                    (codex::FetchStatus::NoCredential, _) => Err(failed("Codex 로그인 확인 필요")),
                    (codex::FetchStatus::Expired, _) => Err(failed(
                        "Codex 토큰이 거부됐습니다. Codex 앱에서 로그인하세요.",
                    )),
                    (codex::FetchStatus::RateLimited, _) => {
                        Err(failed("Codex 조회가 일시적으로 제한됐습니다."))
                    }
                    (codex::FetchStatus::NetworkError, _) => {
                        Err(failed("Codex 네트워크 조회 실패"))
                    }
                    (codex::FetchStatus::SchemaChanged | codex::FetchStatus::Ok, _) => {
                        Err(failed("Codex 응답 해석 실패"))
                    }
                }
            }
            Provider::CommandCode { http, store, base, last_key } => {
                // Store messages may come from arbitrary injected code; never expose them.
                let key = store.load(COMMAND_CODE_RESOURCE);
                if cancel.is_cancelled() || Instant::now() >= deadline { return Err(cancelled()); }
                let key = match key {
                    Ok(Some(key)) if !key.trim().is_empty() => key,
                    Ok(_) => {
                        *last_key.lock().unwrap() = None;
                        return Err(FetchError::NotConnected("Command Code API key not connected".into()));
                    }
                    Err(_) => {
                        *last_key.lock().unwrap() = None;
                        return Err(FetchError::NotConnected("Command Code credential unavailable".into()));
                    }
                };
                {
                    let mut previous = last_key.lock().unwrap();
                    if previous.as_ref().is_some_and(|old| old != &key) {
                        *previous = Some(key);
                        return Err(FetchError::NotConnected("Command Code credential changed; refresh again".into()));
                    }
                    *previous = Some(key.clone());
                }
                let http = GuardedTransport {
                    inner: http,
                    cancel: cancel.clone(),
                    deadline,
                };
                // Recheck even on HTTP/schema failure so a detected switch clears old values.
                let result = command_code::fetch_with_key(&http, &base, &key);
                if cancel.is_cancelled() || Instant::now() >= deadline { return Err(cancelled()); }
                let after = store.load(COMMAND_CODE_RESOURCE);
                if cancel.is_cancelled() || Instant::now() >= deadline { return Err(cancelled()); }
                if !matches!(after, Ok(Some(ref current)) if current == &key) {
                    *last_key.lock().unwrap() = None;
                    return Err(FetchError::NotConnected("Command Code credential changed or unavailable".into()));
                }
                result.map_err(|e| failed(e.0))
            }
            Provider::OpenCode { http, store } => {
                let key = store
                    .load(OPENCODE_RESOURCE)
                    .map_err(|_| failed("OpenCode Go 자격 증명 조회 실패"))?;
                if cancel.is_cancelled() {
                    return Err(cancelled());
                }
                let Some(key) = key.filter(|k| !k.trim().is_empty()) else {
                    return Ok(ProviderSnapshot::default());
                };
                let http = GuardedTransport {
                    inner: http,
                    cancel,
                    deadline,
                };
                opencode::fetch_with_key(&http, &key).map_err(|e| failed(e.0))
            }
        }
    }
}
struct BusyGuard(Arc<AtomicBool>);
impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
impl UsageSource for ProviderSource {
    fn fetch(&self, cancellation: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        if self
            .busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(failed("previous provider fetch is still running"));
        }
        let deadline = Instant::now() + self.timeout;
        let (tx, rx) = mpsc::sync_channel(1);
        let provider = self.provider.clone();
        let cancel = cancellation.clone();
        let guard = BusyGuard(self.busy.clone());
        if thread::Builder::new()
            .name("quotra-provider-source".into())
            .spawn(move || {
                let result = provider.run(cancel, deadline);
                // Release before publishing completion so an immediate refresh cannot
                // spuriously observe a finished provider as still in flight.
                drop(guard);
                let _ = tx.send(result);
            })
            .is_err()
        {
            return Err(failed("provider worker could not start"));
        }
        loop {
            if cancellation.is_cancelled() {
                return Err(cancelled());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(if matches!(self.provider, Provider::CommandCode { .. }) {
                    FetchError::NotConnected("Command Code fetch timed out".into())
                } else { failed("provider fetch timed out") });
            }
            match rx.recv_timeout(remaining.min(POLL)) {
                Ok(result) => {
                    if cancellation.is_cancelled() {
                        return Err(cancelled());
                    }
                    if Instant::now() >= deadline {
                        return Err(if matches!(self.provider, Provider::CommandCode { .. }) {
                            FetchError::NotConnected("Command Code fetch timed out".into())
                        } else { failed("provider fetch timed out") });
                    }
                    return result;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(failed("provider worker failed"))
                }
            }
        }
    }
}

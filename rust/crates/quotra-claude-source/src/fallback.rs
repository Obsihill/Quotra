//! Explicit, read-only composition of OAuth and the existing statusline bridge.
use super::{snapshot, ClaudeSource, Gate, BUSY, CANCELLED, CANCEL_POLL};
use chrono::{DateTime, Duration, Utc};
use quotra_claude::{
    credential_file::{ExplicitPath, FileCredentialSource},
    usage::{CredentialSource, HttpsUsageTransport, UsageTransport},
};
use quotra_providers::ProviderSnapshot;
use quotra_runtime::{CancellationToken, FetchError, UsageSource};
use quotra_statusline::Bridge;
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
};

const BINDING_FAILED: &str = "Claude credential binding unavailable or changed";
const CHANGED: &str = "Claude account changed; refresh login";
pub const STATUSLINE_NOTE: &str = "Claude Code 상태줄에서 받은 한도";
pub const CACHED_NOTE: &str = "Claude Code 상태줄의 마지막 측정값";
type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BindingMode {
    Pinned,
    FollowLogin,
}

enum Binding {
    Unbound,
    Bound { digest: String, generation: Option<u64>, last_live: Option<i64> },
    Revoked,
}

impl Binding {
    fn invalidate(&mut self, mode: BindingMode) {
        if matches!(self, Self::Bound { .. }) {
            *self = match mode {
                BindingMode::Pinned => Self::Revoked,
                BindingMode::FollowLogin => Self::Unbound,
            };
        }
    }

    fn accept(&mut self, digest: String, mode: BindingMode) -> Result<Option<u64>, FetchError> {
        static NEXT_GENERATION: AtomicU64 = AtomicU64::new(0);
        match self {
            Self::Bound { digest: current, generation, .. } if *current == digest => Ok(*generation),
            Self::Bound { .. } => {
                self.invalidate(mode);
                Err(binding_failed())
            }
            Self::Revoked => Err(binding_failed()),
            Self::Unbound => {
                let generation = if mode == BindingMode::FollowLogin {
                    let previous = NEXT_GENERATION
                        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                        .map_err(|_| binding_failed())?;
                    Some(previous + 1)
                } else {
                    None
                };
                *self = Self::Bound { digest, generation, last_live: None };
                Ok(generation)
            }
        }
    }
}

/// Opt-in source bound to one explicitly selected trusted home. It does not
/// install, remove, collect, read settings, discover paths or change files.
/// The transport must follow `UsageTransport`'s security contract.
pub struct StatuslineFallbackSource<T> {
    home: PathBuf,
    oauth: ClaudeSource<FileCredentialSource<ExplicitPath>, T>,
    busy: Arc<AtomicBool>,
    binding: Arc<Mutex<Binding>>,
    mode: BindingMode,
    clock: Clock,
}
impl<T> Clone for StatuslineFallbackSource<T> {
    fn clone(&self) -> Self {
        Self {
            home: self.home.clone(),
            oauth: self.oauth.clone(),
            busy: self.busy.clone(),
            binding: self.binding.clone(),
            mode: self.mode,
            clock: self.clock.clone(),
        }
    }
}
impl StatuslineFallbackSource<HttpsUsageTransport> {
    /// Inert construction, with a selected home rather than system discovery.
    pub fn new(home: impl Into<PathBuf>) -> Result<Self, FetchError> {
        let transport = HttpsUsageTransport::new().map_err(super::classify)?;
        Self::with_transport(home, transport)
    }

    /// Use one history generation for the checked credential. A changed login
    /// disconnects the old generation before the next poll can bind the new one.
    pub fn for_widget(home: impl Into<PathBuf>) -> Result<Self, FetchError> {
        let transport = HttpsUsageTransport::new().map_err(super::classify)?;
        Self::build(
            home.into(), transport, || Utc::now().timestamp(), BindingMode::FollowLogin,
        )
    }
}
impl<T> StatuslineFallbackSource<T> {
    pub fn with_transport(home: impl Into<PathBuf>, transport: T) -> Result<Self, FetchError> {
        Self::with_clock(home, transport, || Utc::now().timestamp())
    }
    pub fn with_clock(
        home: impl Into<PathBuf>,
        transport: T,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Result<Self, FetchError> {
        Self::build(home.into(), transport, clock, BindingMode::Pinned)
    }

    fn build(
        home: PathBuf,
        transport: T,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
        mode: BindingMode,
    ) -> Result<Self, FetchError> {
        // The bridge validates the home without touching the filesystem. Its
        // required command is unused by read(); no settings are consulted.
        Bridge::new(home.clone(), "quotra-read-only").map_err(|_| binding_failed())?;
        let clock: Clock = Arc::new(clock);
        let oauth_clock = clock.clone();
        let oauth = ClaudeSource::with_clock(
            FileCredentialSource::new(ExplicitPath(home.join(".credentials.json"))),
            transport,
            move || oauth_clock(),
        );
        Ok(Self {
            home,
            oauth,
            busy: Arc::new(AtomicBool::new(false)),
            binding: Arc::new(Mutex::new(Binding::Unbound)),
            mode,
            clock,
        })
    }
}
fn binding_failed() -> FetchError {
    FetchError::NotConnected(BINDING_FAILED.into())
}

// Once an established binding becomes unreliable, do not revive it even if
// the old file subsequently reappears. Clones share this latch.
fn revoke(binding: &Mutex<Binding>, mode: BindingMode) -> FetchError {
    if let Ok(mut state) = binding.lock() {
        state.invalidate(mode);
    }
    binding_failed()
}

// Compare the complete file bytes and the file handle, not just the token or
// the truncated statusline history key. Paths and ancestors must be trusted.
struct FileState {
    bytes: Vec<u8>,
    id: same_file::Handle,
}
fn safe_metadata(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !m.file_type().is_symlink()
}
fn check_dirs(path: &Path) -> Result<(), ()> {
    let mut part = PathBuf::new();
    for c in path.components() {
        part.push(c.as_os_str());
        if matches!(c, Component::Prefix(_)) {
            continue;
        }
        let m = fs::symlink_metadata(&part).map_err(|_| ())?;
        if !safe_metadata(&m) || !m.is_dir() {
            return Err(());
        }
    }
    Ok(())
}
fn open_checked(path: &Path) -> Result<File, ()> {
    let m = fs::symlink_metadata(path).map_err(|_| ())?;
    if !safe_metadata(&m) || !m.is_file() {
        return Err(());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| ())?;
    let m = file.metadata().map_err(|_| ())?;
    if !safe_metadata(&m) || !m.is_file() {
        return Err(());
    }
    Ok(file)
}
fn read_once(path: &Path) -> Result<FileState, ()> {
    let mut file = open_checked(path)?;
    if file.metadata().map_err(|_| ())?.len() > quotra_statusline::MAX_CREDENTIAL_BYTES {
        return Err(());
    }
    let id = same_file::Handle::from_file(file.try_clone().map_err(|_| ())?).map_err(|_| ())?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(quotra_statusline::MAX_CREDENTIAL_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() as u64 > quotra_statusline::MAX_CREDENTIAL_BYTES {
        return Err(());
    }
    Ok(FileState { bytes, id })
}
fn same(a: &FileState, b: &FileState) -> bool {
    a.id == b.id && a.bytes == b.bytes
}
fn read_state(home: &Path) -> Result<FileState, ()> {
    check_dirs(home)?;
    let path = home.join(".credentials.json");
    let first = read_once(&path)?;
    let second = read_once(&path)?;
    check_dirs(home)?;
    if !same(&first, &second) {
        return Err(());
    }
    Ok(first)
}
fn initial(home: &Path) -> Result<FileState, ()> {
    let before = read_state(home)?;
    // No fallback on corrupt, unreadable or absent OAuth credentials: the
    // bridge's fingerprint alone does not establish a usable OAuth binding.
    let mut source = FileCredentialSource::new(ExplicitPath(home.join(".credentials.json")));
    source.read_credential().map_err(|_| ())?;
    let after = read_state(home)?;
    if !same(&before, &after) {
        return Err(());
    }
    Ok(before)
}
fn unchanged(home: &Path, initial: &FileState) -> bool {
    read_state(home).is_ok_and(|current| same(initial, &current))
}
fn instant(seconds: i64) -> Option<DateTime<Utc>> {
    // Restrict to a safe range before the bridge adds its five-second tolerance.
    (0..=253_402_300_794)
        .contains(&seconds)
        .then(|| DateTime::from_timestamp(seconds, 0))
        .flatten()
}
fn fresh(value: &quotra_claude::usage::Snapshot, now: DateTime<Utc>) -> bool {
    let Some(captured) = value.captured_at else {
        return false;
    };
    if captured > now + Duration::seconds(5)
        || now.signed_duration_since(captured) > quotra_claude::statusline::MAX_SAMPLE_AGE
    {
        return false;
    }
    [
        &value.primary,
        value.secondary.as_ref().unwrap_or(&value.primary),
    ]
    .iter()
    .all(|w| w.resets_at.is_some_and(|r| r > now))
}

fn statusline_sample(
    home: &Path,
    before: &FileState,
    clock: &dyn Fn() -> i64,
    binding: &Mutex<Binding>,
    mode: BindingMode,
    allow_cache: bool,
) -> Result<Option<ProviderSnapshot>, FetchError> {
    let bridge = Bridge::new(home, "quotra-read-only").map_err(|_| binding_failed())?;
    let now = instant(clock()).ok_or_else(binding_failed)?;
    let sample = if allow_cache { bridge.read_cached(now) } else { bridge.read(now) };
    if !unchanged(home, before) {
        return Err(revoke(binding, mode));
    }
    let sample = match sample {
        Ok(sample) => sample,
        Err(_) if mode == BindingMode::FollowLogin => return Ok(None),
        Err(_) => return Err(revoke(binding, mode)),
    };
    let now = instant(clock()).ok_or_else(binding_failed)?;
    Ok(sample.filter(|value| allow_cache || fresh(value, now)).map(|mut value| {
        value.note = Some(match mode {
            BindingMode::Pinned => "Claude 상태줄에서 받은 한도 · OAuth 조회 실패",
            BindingMode::FollowLogin if !fresh(&value, now) => CACHED_NOTE,
            BindingMode::FollowLogin => STATUSLINE_NOTE,
        }.into());
        snapshot(value)
    }))
}

// Pinned callers keep isolated observations. The widget uses the checked
// credential generation and never exports the credential digest to the UI.
fn assign_history(mut value: ProviderSnapshot, generation: Option<u64>) -> ProviderSnapshot {
    value.history_key = Some(match generation {
        Some(id) => format!("claude-local-{id}"),
        None => format!("claude-ephemeral-{}", uuid::Uuid::new_v4().simple()),
    });
    value
}
impl<T: UsageTransport + Send + 'static> StatuslineFallbackSource<T> {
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
        let home = self.home.clone();
        let oauth = self.oauth.clone();
        let clock = self.clock.clone();
        let binding = self.binding.clone();
        let mode = self.mode;
        let worker_cancel = cancelled.clone();
        let (send, receive) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("quotra-claude-fallback".into())
            .spawn(move || {
                let _gate = gate;
                let result = (|| {
                    {
                        let bound = binding.lock().map_err(|_| binding_failed())?;
                        if matches!(*bound, Binding::Revoked) {
                            return Err(binding_failed());
                        }
                    }
                    let before = initial(&home).map_err(|_| revoke(&binding, mode))?;
                    let login = || match mode {
                        BindingMode::Pinned => Ok(quotra_claude::fingerprint(&before.bytes)),
                        BindingMode::FollowLogin => Bridge::new(&home, "quotra-read-only")
                            .and_then(|b| b.login_key(&before.bytes))
                            .map_err(|_| revoke(&binding, mode)),
                    };
                    let key = login()?;
                    let generation = binding.lock().map_err(|_| binding_failed())?
                        .accept(key.clone(), mode)?;
                    let publish = |value: ProviderSnapshot| {
                        if login()? != key || !unchanged(&home, &before) {
                            return Err(revoke(&binding, mode));
                        }
                        if mode == BindingMode::FollowLogin && value.note.as_deref() != Some(CACHED_NOTE) {
                            if let Binding::Bound { last_live, .. } = &mut *binding.lock().map_err(|_| binding_failed())? {
                                *last_live = Some(value.captured_at.map_or_else(|| clock(), |at| at.timestamp()));
                            }
                        }
                        Ok(assign_history(value, generation))
                    };
                    if worker_cancel() {
                        return Err(FetchError::Failed(CANCELLED.into()));
                    }
                    if mode == BindingMode::FollowLogin {
                        let sample = statusline_sample(&home, &before, &*clock, &binding, mode, false)?;
                        if worker_cancel() {
                            return Err(FetchError::Failed(CANCELLED.into()));
                        }
                        if let Some(value) = sample {
                            return publish(value);
                        }
                    }
                    let oauth_result = oauth.run(worker_cancel.clone());
                    if !unchanged(&home, &before) {
                        return Err(revoke(&binding, mode));
                    }
                    if matches!(&oauth_result, Err(FetchError::NotConnected(s)) if s == CHANGED) {
                        revoke(&binding, mode);
                        return oauth_result;
                    }
                    if worker_cancel() {
                        return Err(FetchError::Failed(CANCELLED.into()));
                    }
                    match oauth_result {
                        Ok(value) => publish(value),
                        Err(err) => {
                            // Never turn cancellation, a still-running operation, or a
                            // detected switch into a success, even if a sample exists.
                            if matches!(&err, FetchError::Failed(s) if s == CANCELLED || s == BUSY)
                            {
                                return Err(err);
                            }
                            let cached = mode == BindingMode::FollowLogin && matches!(err, FetchError::Failed(_));
                            match statusline_sample(&home, &before, &*clock, &binding, mode, cached)? {
                                Some(value) => {
                                    // A stale sample on disk must never replace a newer
                                    // successful lookup already shown by the widget.
                                    if value.note.as_deref() == Some(CACHED_NOTE) {
                                        if let Binding::Bound { last_live: Some(last), .. } = &*binding.lock().map_err(|_| binding_failed())? {
                                            if value.captured_at.is_none_or(|at| at.timestamp() < *last) {
                                                return Err(err);
                                            }
                                        }
                                    }
                                    publish(value)
                                }
                                None => Err(err),
                            }
                        }
                    }
                })();
                drop(_gate);
                let _ = send.send(result);
            });
        if worker.is_err() {
            return Err(FetchError::Failed(
                "Could not start Claude fallback worker".into(),
            ));
        }
        loop {
            if cancelled() {
                return Err(FetchError::Failed(CANCELLED.into()));
            }
            match receive.recv_timeout(CANCEL_POLL) {
                Ok(value) => {
                    return if cancelled() {
                        Err(FetchError::Failed(CANCELLED.into()))
                    } else {
                        value
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(FetchError::Failed("Claude fallback worker failed".into()))
                }
            }
        }
    }
}
#[cfg(test)]
mod tests;

impl<T: UsageTransport + Send + 'static> UsageSource for StatuslineFallbackSource<T> {
    fn fetch(&self, cancellation: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
        let token = cancellation.clone();
        self.run(move || token.is_cancelled())
    }
}

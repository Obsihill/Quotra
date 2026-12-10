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
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
};

const BINDING_FAILED: &str = "Claude credential binding unavailable or changed";
const CHANGED: &str = "Claude account changed; refresh login";
type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

enum Binding {
    Unbound,
    Bound(String),
    Revoked,
}

/// Opt-in source bound to one explicitly selected trusted home. It does not
/// install, remove, collect, read settings, discover paths or change files.
/// The transport must follow `UsageTransport`'s security contract.
pub struct StatuslineFallbackSource<T> {
    home: PathBuf,
    oauth: ClaudeSource<FileCredentialSource<ExplicitPath>, T>,
    busy: Arc<AtomicBool>,
    binding: Arc<Mutex<Binding>>,
    clock: Clock,
}
impl<T> Clone for StatuslineFallbackSource<T> {
    fn clone(&self) -> Self {
        Self {
            home: self.home.clone(),
            oauth: self.oauth.clone(),
            busy: self.busy.clone(),
            binding: self.binding.clone(),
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
        let home = home.into();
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
            clock,
        })
    }
}
fn binding_failed() -> FetchError {
    FetchError::NotConnected(BINDING_FAILED.into())
}

// Once an established binding becomes unreliable, do not revive it even if
// the old file subsequently reappears. Clones share this latch.
fn revoke(binding: &Mutex<Binding>) -> FetchError {
    if let Ok(mut state) = binding.lock() {
        if matches!(*state, Binding::Bound(_)) {
            *state = Binding::Revoked;
        }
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
        || now.signed_duration_since(captured) > Duration::minutes(2)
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
// A fresh opaque key for EACH accepted observation prevents app-core's
// unconditional sampler from joining source/account histories or building a
// multi-point forecast. See README for the memory and persistence caveats.
fn isolate(mut value: ProviderSnapshot) -> ProviderSnapshot {
    value.history_key = Some(format!(
        "claude-ephemeral-{}",
        uuid::Uuid::new_v4().simple()
    ));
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
                    let before = initial(&home).map_err(|_| revoke(&binding))?;
                    // Never silently switch even between polls. A fresh source and
                    // coordinator invalidation are required after any byte change.
                    {
                        let mut bound = binding.lock().map_err(|_| binding_failed())?;
                        let digest = quotra_claude::fingerprint(&before.bytes);
                        match &*bound {
                            Binding::Bound(old) if old != &digest => {
                                *bound = Binding::Revoked;
                                return Err(binding_failed());
                            }
                            Binding::Unbound => *bound = Binding::Bound(digest),
                            Binding::Revoked => return Err(binding_failed()),
                            _ => (),
                        }
                    }
                    if worker_cancel() {
                        return Err(FetchError::Failed(CANCELLED.into()));
                    }
                    let oauth_result = oauth.run(worker_cancel.clone());
                    if !unchanged(&home, &before) {
                        return Err(revoke(&binding));
                    }
                    if matches!(&oauth_result, Err(FetchError::NotConnected(s)) if s == CHANGED) {
                        revoke(&binding);
                        return oauth_result;
                    }
                    if worker_cancel() {
                        return Err(FetchError::Failed(CANCELLED.into()));
                    }
                    match oauth_result {
                        Ok(value) => Ok(isolate(value)),
                        Err(err) => {
                            // Never turn cancellation, a still-running operation, or a
                            // detected switch into a success, even if a sample exists.
                            if matches!(&err, FetchError::Failed(s) if s == CANCELLED || s == BUSY)
                            {
                                return Err(err);
                            }
                            let bridge = Bridge::new(home.clone(), "quotra-read-only")
                                .map_err(|_| binding_failed())?;
                            let now = instant(clock()).ok_or_else(binding_failed)?;
                            let sample = bridge.read(now).map_err(|_| revoke(&binding))?;
                            if !unchanged(&home, &before) {
                                return Err(revoke(&binding));
                            }
                            let now = instant(clock()).ok_or_else(binding_failed)?;
                            match sample.filter(|v| fresh(v, now)) {
                                Some(mut value) => {
                                    value.note = Some(
                                        "Claude 상태줄에서 받은 한도 · OAuth 조회 실패".into(),
                                    );
                                    Ok(isolate(snapshot(value)))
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

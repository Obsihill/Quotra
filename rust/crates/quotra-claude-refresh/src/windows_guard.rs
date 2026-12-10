//! Windows read-only preflight. This is NOT a file update transaction.
//! Requires a trusted, local directory and cooperative lock users. It never
//! writes credentials or journals and cannot safely bridge handle release to
//! an atomic replacement. See README before use.
use crate::{PreparedRefresh, MAX_JSON_BYTES};
use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, GetFileInformationByHandle, SetFileInformationByHandle,
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};

const DELETE: u32 = 0x0001_0000;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const MAX_LOCK_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardError {
    InvalidPath,
    UnsafePath,
    Busy,
    Unavailable,
    InvalidCredential,
    InputTooLarge,
    FileChanged,
}
impl fmt::Display for GuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidPath => "invalid credential path",
            Self::UnsafePath => "unsafe credential path",
            Self::Busy => "refresh lock busy",
            Self::Unavailable => "guard unavailable",
            Self::InvalidCredential => "invalid credential",
            Self::InputTooLarge => "credential exceeds size limit",
            Self::FileChanged => "credential file changed",
        })
    }
}
impl std::error::Error for GuardError {}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity {
    volume: u32,
    high: u32,
    low: u32,
}
fn information(file: &File) -> Result<BY_HANDLE_FILE_INFORMATION, GuardError> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: live owned handle and writable struct with matching Windows ABI.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
        return Err(GuardError::Unavailable);
    }
    Ok(info)
}
fn identity(info: &BY_HANDLE_FILE_INFORMATION) -> Identity {
    Identity {
        volume: info.dwVolumeSerialNumber,
        high: info.nFileIndexHigh,
        low: info.nFileIndexLow,
    }
}
fn check_components(path: &Path) -> Result<(), GuardError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(GuardError::InvalidPath);
    }
    // UNC / device paths and alternate data streams are not supported.
    let mut parts = path.components();
    match parts.next() {
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_)) => {}
        _ => return Err(GuardError::InvalidPath),
    }
    let file = path.file_name().ok_or(GuardError::InvalidPath)?;
    if file.to_string_lossy().contains(':') {
        return Err(GuardError::InvalidPath);
    }
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        let md = fs::symlink_metadata(ancestor).map_err(|_| GuardError::Unavailable)?;
        if md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(GuardError::UnsafePath);
        }
    }
    Ok(())
}
fn open_credential(path: &Path) -> Result<(File, Identity), GuardError> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| GuardError::Unavailable)?;
    let info = information(&file)?;
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0
        || info.nNumberOfLinks != 1
    {
        return Err(GuardError::UnsafePath);
    }
    Ok((file, identity(&info)))
}
struct OwnedLock {
    handle: File,
}
impl OwnedLock {
    fn create(path: &Path, deadline: Instant) -> Result<Self, GuardError> {
        loop {
            match fs::create_dir(path) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if Instant::now() >= deadline {
                        return Err(GuardError::Busy);
                    }
                    thread::sleep(
                        Duration::from_millis(25)
                            .min(deadline.saturating_duration_since(Instant::now())),
                    );
                }
                Err(_) => return Err(GuardError::Unavailable),
            }
        }
        // No secret data are written to the directory. A trusted parent is required
        // across the create/open gap. Once open, DELETE sharing is denied.
        let handle = match OpenOptions::new()
            .read(true)
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        {
            Ok(h) => h,
            // Fail closed: the pathname may have been replaced after mkdir.
            // Leave any orphan for manual inspection rather than deleting it.
            Err(_) => return Err(GuardError::Unavailable),
        };
        let info = information(&handle)?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
        {
            return Err(GuardError::UnsafePath);
        }
        Ok(Self { handle })
    }
}
impl Drop for OwnedLock {
    fn drop(&mut self) {
        // Delete the directory referenced by OUR handle, not whatever now has
        // the pathname. Do not recurse or remove an existing foreign lock.
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        unsafe {
            SetFileInformationByHandle(
                self.handle.as_raw_handle() as _,
                FileDispositionInfo,
                &info as *const _ as _,
                std::mem::size_of_val(&info) as u32,
            );
        }
    }
}

/// Holds the two C#-compatible mkdir locks and a handle which denies new write
/// and delete opens of this exact file. No replace or recovery operation exists.
pub struct GuardedSnapshot {
    file: File,
    path: PathBuf,
    identity: Identity,
    locks: Vec<OwnedLock>,
}
impl fmt::Debug for GuardedSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GuardedSnapshot([REDACTED])")
    }
}
impl GuardedSnapshot {
    pub fn acquire(path: &Path, wait: Duration) -> Result<Self, GuardError> {
        check_components(path)?;
        let parent = path.parent().ok_or(GuardError::InvalidPath)?;
        let mut legacy = path.as_os_str().to_os_string();
        legacy.push(".lock");
        let deadline = Instant::now() + wait.min(MAX_LOCK_WAIT);
        let locks = vec![
            OwnedLock::create(&parent.join(".oauth_refresh.lock"), deadline)?,
            OwnedLock::create(Path::new(&legacy), deadline)?,
        ];
        // Check again after acquiring the locks; this remains a trusted-parent precondition.
        check_components(path)?;
        let (file, identity) = open_credential(path)?;
        Ok(Self {
            file,
            path: path.to_owned(),
            identity,
            locks,
        })
    }
    /// A bounded read while the deny-write/delete handle remains open.
    pub fn prepare(&mut self) -> Result<PreparedRefresh, GuardError> {
        self.recheck()?;
        self.file
            .seek(SeekFrom::Start(0))
            .map_err(|_| GuardError::Unavailable)?;
        let mut bytes = Vec::new();
        (&mut self.file)
            .take(MAX_JSON_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| GuardError::Unavailable)?;
        if bytes.len() > MAX_JSON_BYTES {
            return Err(GuardError::InputTooLarge);
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| GuardError::InvalidCredential)?;
        PreparedRefresh::prepare(text).map_err(|_| GuardError::InvalidCredential)
    }
    pub fn recheck(&self) -> Result<(), GuardError> {
        check_components(&self.path)?;
        let (_, current) = open_credential(&self.path)?;
        if current != self.identity {
            return Err(GuardError::FileChanged);
        }
        Ok(())
    }
}
impl Drop for GuardedSnapshot {
    fn drop(&mut self) {
        // Explicit reverse order: legacy lock, then current lock.
        while let Some(lock) = self.locks.pop() {
            drop(lock);
        }
    }
}

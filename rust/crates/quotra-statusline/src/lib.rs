//! Explicitly opt-in filesystem adapter for Claude Code's statusline.
//!
//! No path discovery, networking, logging, or credential writes occur here. Callers
//! supply a trusted absolute Claude home and an exact managed command. These are
//! security boundaries: the directory and its ancestors must not be writable by an
//! adversary. Checks reject existing links/reparse points, but cannot prevent an
//! adversary from swapping directories between filesystem operations. The lock
//! serializes only users of this crate; other writers can still race the final
//! compare-and-replace. Do not treat it as a filesystem compare-and-swap.

use chrono::{DateTime, Utc};
mod login;
#[cfg(windows)]
mod registration;
#[cfg(windows)]
pub use registration::{bundled_bridge, Registration};
#[cfg(test)]
mod tests;
use quotra_claude::{fingerprint, statusline, usage::Snapshot};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

pub const MAX_SETTINGS_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_INPUT_BYTES: usize = 1024 * 1024;
pub const MAX_CREDENTIAL_BYTES: u64 = 1024 * 1024;
pub const MAX_SAMPLE_BYTES: u64 = 16_384;
const MAX_BINDING_BYTES: u64 = 64;

/// Sanitized errors, deliberately excluding paths, settings, input and credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Io,
    UnsafePath,
    TooLarge,
    InvalidSettings,
    InvalidInput,
    UnrelatedStatusline,
    Changed,
    Busy,
    Unsupported,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "statusline bridge: {self:?}")
    }
}
impl std::error::Error for Error {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Updated,
    Unchanged,
}

pub struct Bridge {
    home: PathBuf,
    command: String,
}
impl Bridge {
    /// No I/O; the caller must explicitly choose both the home and exact command.
    pub fn new(
        home: impl Into<PathBuf>,
        managed_command: impl Into<String>,
    ) -> Result<Self, Error> {
        let home = home.into();
        let command = managed_command.into();
        if !home.is_absolute()
            || home.components().any(|c| matches!(c, Component::ParentDir))
            || command.trim().is_empty()
            || command.contains('\0')
        {
            return Err(Error::UnsafePath);
        }
        #[cfg(windows)]
        {
            use std::path::Prefix;
            if !matches!(home.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
            {
                return Err(Error::UnsafePath);
            }
            for c in home.components() {
                if let Component::Normal(s) = c {
                    let s = s.to_str().ok_or(Error::UnsafePath)?;
                    if s.contains(':') || s.ends_with([' ', '.']) {
                        return Err(Error::UnsafePath);
                    }
                    // Reserved Win32 devices and alternate streams are never valid homes.
                    let stem = s
                        .split('.')
                        .next()
                        .unwrap_or("")
                        .trim_end_matches(' ')
                        .to_ascii_uppercase();
                    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) {
                        return Err(Error::UnsafePath);
                    }
                    if let Some(n) = stem
                        .strip_prefix("COM")
                        .or_else(|| stem.strip_prefix("LPT"))
                    {
                        if matches!(
                            n,
                            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                        ) {
                            return Err(Error::UnsafePath);
                        }
                    }
                }
            }
        }
        Ok(Self { home, command })
    }
    pub fn is_installed(&self) -> Result<bool, Error> {
        ensure_dirs(&self.home, false)?;
        let settings = load_settings(&self.home.join("settings.json"))?.0;
        Ok(managed(&settings, &self.command))
    }
    pub fn install(&self) -> Result<Change, Error> {
        self.update(true, || {})
    }
    pub fn remove(&self) -> Result<Change, Error> {
        self.update(false, || {})
    }

    fn update(&self, install: bool, before_commit: impl FnOnce()) -> Result<Change, Error> {
        // Missing homes are only created on an explicit install.
        ensure_dirs(&self.home, install)?;
        if !self.home.exists() {
            return Ok(Change::Unchanged);
        }
        let _lock = lock(&self.home)?;
        let path = self.home.join("settings.json");
        let (settings, original) = load_settings(&path)?;
        let transformed = if install {
            statusline::install_settings(&settings, &self.command)
                .map_err(|_| Error::UnrelatedStatusline)?
        } else {
            statusline::remove_settings(&settings, &self.command)
                .map_err(|_| Error::InvalidSettings)?
        };
        if transformed == settings {
            return Ok(Change::Unchanged);
        }
        // Keep every unrelated raw JSON value byte-for-byte. Re-serializing a
        // Value can silently round large numbers in unrelated settings.
        let mut raw: std::collections::BTreeMap<String, Box<serde_json::value::RawValue>> =
            match &original {
                Some(file) => {
                    serde_json::from_slice(&file.bytes).map_err(|_| Error::InvalidSettings)?
                }
                None => Default::default(),
            };
        if install {
            let line = serde_json::to_string(&transformed["statusLine"])
                .map_err(|_| Error::InvalidSettings)?;
            raw.insert(
                "statusLine".into(),
                serde_json::value::RawValue::from_string(line)
                    .map_err(|_| Error::InvalidSettings)?,
            );
        } else {
            raw.remove("statusLine");
        }
        let mut data = serde_json::to_vec_pretty(&raw).map_err(|_| Error::InvalidSettings)?;
        data.push(b'\n');
        if data.len() as u64 > MAX_SETTINGS_BYTES {
            return Err(Error::TooLarge);
        }
        let temp = Temp::write_settings(&self.home, &path, original.is_some(), &data)?;
        before_commit();
        ensure_dirs(&self.home, false)?;
        if !matches_original(&path, original.as_ref(), MAX_SETTINGS_BYTES)? {
            return Err(Error::Changed);
        }
        if original.is_some() {
            replace_settings(&temp.path, &path)?;
        } else {
            // Unlike rename, hard_link never replaces a newly-created destination.
            fs::hard_link(&temp.path, &path).map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    Error::Changed
                } else {
                    Error::Io
                }
            })?;
        }
        Ok(Change::Updated)
    }

    /// Publish a quota-only sample; input is private and is never logged.
    /// Bind the session to the login, and each sample to the exact credential.
    pub fn collect(&self, input: &str, now: DateTime<Utc>) -> Result<(), Error> {
        self.collect_inner(input, now, || {})
    }
    fn collect_inner(
        &self,
        input: &str,
        now: DateTime<Utc>,
        before_publish: impl FnOnce(),
    ) -> Result<(), Error> {
        if input.len() > MAX_INPUT_BYTES {
            return Err(Error::TooLarge);
        }
        ensure_dirs(&self.home, false)?;
        let credentials = self.home.join(".credentials.json");
        let initial = read_checked(&credentials, MAX_CREDENTIAL_BYTES)?.ok_or(Error::Io)?;
        let (session, mut sample) = statusline::collect_sample(input, &initial.bytes, None, now)
            .map_err(|_| Error::InvalidInput)?;
        let fp = self.login_key(&initial.bytes)?;
        let legacy = fingerprint(&initial.bytes);
        if fp != legacy {
            sample["login_fingerprint"] = json!(fp);
        }
        let dir = self.home.join("quotra");
        ensure_dirs(&dir, true)?;
        let _lock = lock(&dir)?;
        let binding_path = dir.join(format!("session-{session}.txt"));
        // create_new makes binding immutable even across independent processes.
        match create_private(&binding_path) {
            Ok(mut file) => {
                file.write_all(fp.as_bytes()).map_err(|_| Error::Io)?;
                file.sync_all().map_err(|_| Error::Io)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(_) => return Err(Error::Io),
        }
        let mut binding = read_checked(&binding_path, MAX_BINDING_BYTES)?.ok_or(Error::Changed)?;
        // Upgrade a 0.1.8 session only while its original credentials still match.
        if binding.bytes == legacy.as_bytes() && fp != legacy {
            let tmp = Temp::write(&dir, "binding-", fp.as_bytes())?;
            if !matches_original(&credentials, Some(&initial), MAX_CREDENTIAL_BYTES)?
                || self.login_key(&initial.bytes)? != fp
                || !matches_original(&binding_path, Some(&binding), MAX_BINDING_BYTES)?
            {
                return Err(Error::Changed);
            }
            // Windows requires releasing our file-identity handle before replacement.
            drop(binding);
            replace_sample(&tmp.path, &binding_path)?;
            binding = read_checked(&binding_path, MAX_BINDING_BYTES)?.ok_or(Error::Changed)?;
        }
        if binding.bytes != fp.as_bytes() {
            return Err(Error::Changed);
        }
        // Claude Code initially omits quota fields. Keep the last valid sample
        // from another session until it expires or newer usage arrives.
        if sample.get("five_hour").is_none() && sample.get("seven_day").is_none() {
            return Ok(());
        }
        let data = serde_json::to_vec(&sample).map_err(|_| Error::InvalidInput)?;
        if data.len() as u64 > MAX_SAMPLE_BYTES {
            return Err(Error::TooLarge);
        }
        let temp = Temp::write(&dir, "sample-", &data)?;
        before_publish();
        ensure_dirs(&dir, false)?;
        if !matches_original(&credentials, Some(&initial), MAX_CREDENTIAL_BYTES)?
            || self.login_key(&initial.bytes)? != fp
            || !matches_original(&binding_path, Some(&binding), MAX_BINDING_BYTES)?
        {
            return Err(Error::Changed);
        }
        let dest = dir.join("statusline-usage.json");
        // Refuse existing links, non-regular files and oversized files.
        let _ = read_checked(&dest, MAX_SAMPLE_BYTES)?;
        replace_sample(&temp.path, &dest)?;
        Ok(())
    }
    /// Return only fresh, valid samples bound to the same credential file and bytes.
    pub fn read(&self, now: DateTime<Utc>) -> Result<Option<Snapshot>, Error> {
        self.read_with_age(now, false)
    }
    /// For the widget's explicitly labelled last-known reading after a failed
    /// refresh. Still check the exact credential, login and each reset time.
    pub fn read_cached(&self, now: DateTime<Utc>) -> Result<Option<Snapshot>, Error> {
        self.read_with_age(now, true)
    }
    fn read_with_age(&self, now: DateTime<Utc>, cached: bool) -> Result<Option<Snapshot>, Error> {
        ensure_dirs(&self.home, false)?;
        let dir = self.home.join("quotra");
        ensure_dirs(&dir, false)?;
        if !dir.exists() {
            return Ok(None);
        }
        let sample = match read_checked(&dir.join("statusline-usage.json"), MAX_SAMPLE_BYTES) {
            Ok(Some(s)) => s,
            Ok(None) | Err(Error::TooLarge) => return Ok(None),
            Err(e) => return Err(e),
        };
        let credential_path = self.home.join(".credentials.json");
        let Some(credentials) = read_checked(&credential_path, MAX_CREDENTIAL_BYTES)? else {
            return Ok(None);
        };
        let Ok(data) = serde_json::from_slice::<Value>(&sample.bytes) else {
            return Ok(None);
        };
        if let Some(key) = data.get("login_fingerprint") {
            if key.as_str() != Some(self.login_key(&credentials.bytes)?.as_str()) {
                return Ok(None);
            }
        }
        let parsed = std::str::from_utf8(&sample.bytes).ok().and_then(|s| {
            if cached {
                statusline::read_cached_sample(s, &credentials.bytes, now)
            } else {
                statusline::read_sample(s, &credentials.bytes, now)
            }
        });
        if !matches_original(&credential_path, Some(&credentials), MAX_CREDENTIAL_BYTES)? {
            return Err(Error::Changed);
        }
        Ok(parsed)
    }
}

/// Display generation is separate from collection so quota storage failure does
/// not suppress the statusline output. It does not perform filesystem I/O.
pub fn display_line(input: &str) -> Result<String, Error> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(Error::TooLarge);
    }
    statusline::display_line(input).map_err(|_| Error::InvalidInput)
}
fn managed(settings: &Value, command: &str) -> bool {
    settings
        .get("statusLine")
        .and_then(|s| s.get("command"))
        .and_then(Value::as_str)
        == Some(command)
}
fn load_settings(path: &Path) -> Result<(Value, Option<FileState>), Error> {
    let original = read_checked(path, MAX_SETTINGS_BYTES)?;
    let settings = match &original {
        None => json!({}),
        Some(f) => {
            serde_json::from_slice::<UniqueJson>(&f.bytes)
                .map_err(|_| Error::InvalidSettings)?
                .0
        }
    };
    if !settings.is_object() {
        return Err(Error::InvalidSettings);
    }
    Ok((settings, original))
}

// serde_json normally accepts duplicate object keys and silently drops earlier
// values. Refuse them recursively rather than rewriting ambiguous settings.
struct UniqueJson(Value);
impl<'de> serde::Deserialize<'de> for UniqueJson {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{Error as _, MapAccess, SeqAccess, Visitor};
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = UniqueJson;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON without duplicate keys")
            }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Bool(v)))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::from(v)))
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::from(v)))
            }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
                serde_json::Number::from_f64(v)
                    .map(|n| UniqueJson(Value::Number(n)))
                    .ok_or_else(|| E::custom("invalid number"))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::String(v.to_owned())))
            }
            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::String(v)))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(v) = seq.next_element::<UniqueJson>()? {
                    values.push(v.0);
                }
                Ok(UniqueJson(Value::Array(values)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut values = serde_json::Map::new();
                while let Some((key, value)) = map.next_entry::<String, UniqueJson>()? {
                    if values.insert(key, value.0).is_some() {
                        return Err(A::Error::custom("duplicate key"));
                    }
                }
                Ok(UniqueJson(Value::Object(values)))
            }
        }
        d.deserialize_any(V)
    }
}

struct FileState {
    bytes: Vec<u8>,
    identity: same_file::Handle,
}
fn read_checked(path: &Path, max: u64) -> Result<Option<FileState>, Error> {
    let first = match open_regular(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return Err(Error::UnsafePath),
        Err(_) => return Err(Error::Io),
    };
    let (bytes, identity) = read_open(first, max)?;
    let second = open_regular(path).map_err(|_| Error::Changed)?;
    let (verify, current) = read_open(second, max)?;
    if identity != current || bytes != verify {
        return Err(Error::Changed);
    }
    Ok(Some(FileState { bytes, identity }))
}
fn read_open(mut f: File, max: u64) -> Result<(Vec<u8>, same_file::Handle), Error> {
    let metadata = f.metadata().map_err(|_| Error::Io)?;
    if !regular(&metadata) {
        return Err(Error::UnsafePath);
    }
    if metadata.len() > max {
        return Err(Error::TooLarge);
    }
    let id = same_file::Handle::from_file(f.try_clone().map_err(|_| Error::Io)?)
        .map_err(|_| Error::Io)?;
    let mut bytes = Vec::new();
    Read::by_ref(&mut f)
        .take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Io)?;
    if bytes.len() as u64 > max {
        return Err(Error::TooLarge);
    }
    Ok((bytes, id))
}
fn matches_original(path: &Path, expected: Option<&FileState>, max: u64) -> Result<bool, Error> {
    let current = read_checked(path, max)?;
    Ok(match (expected, current) {
        (None, None) => true,
        (Some(a), Some(b)) => a.identity == b.identity && a.bytes == b.bytes,
        _ => false,
    })
}
fn regular(metadata: &fs::Metadata) -> bool {
    if !metadata.is_file() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    true
}
fn open_regular(path: &Path) -> std::io::Result<File> {
    // In particular, Windows often rejects opening directories before handle
    // metadata can be inspected. The handle is checked again after open.
    if !regular(&fs::symlink_metadata(path)?) {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut o = OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.custom_flags(0x0020_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = o.open(path)?;
    if !regular(&f.metadata()?) {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(f)
}
fn create_private(path: &Path) -> std::io::Result<File> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    o.open(path)
}

/// Check every existing component; only the final directory may be created.
fn ensure_dirs(path: &Path, create_last: bool) -> Result<(), Error> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        // A Windows drive prefix alone denotes a drive-relative working directory,
        // not the root; check it after the RootDir component has been appended.
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(m) => {
                if m.file_type().is_symlink() || !m.is_dir() {
                    return Err(Error::UnsafePath);
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if m.file_attributes() & 0x400 != 0 {
                        return Err(Error::UnsafePath);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && current == path => {
                if create_last {
                    match fs::create_dir(&current) {
                        Ok(()) => (),
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                        Err(_) => return Err(Error::Io),
                    }
                    let m = fs::symlink_metadata(&current).map_err(|_| Error::Io)?;
                    if m.file_type().is_symlink() || !m.is_dir() {
                        return Err(Error::UnsafePath);
                    }
                    #[cfg(windows)]
                    {
                        use std::os::windows::fs::MetadataExt;
                        if m.file_attributes() & 0x400 != 0 {
                            return Err(Error::UnsafePath);
                        }
                    }
                }
                return Ok(());
            }
            Err(_) => return Err(Error::Io),
        }
    }
    Ok(())
}
fn lock(dir: &Path) -> Result<File, Error> {
    let path = dir.join(".quotra-statusline.lock");
    let file = match create_private(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            open_regular(&path).map_err(|_| Error::UnsafePath)?
        }
        Err(_) => return Err(Error::Io),
    };
    file.try_lock().map_err(|_| Error::Busy)?;
    Ok(file)
}
struct Temp {
    path: PathBuf,
}
impl Temp {
    fn write_settings(
        dir: &Path,
        target: &Path,
        existing: bool,
        bytes: &[u8],
    ) -> Result<Self, Error> {
        #[cfg(not(windows))]
        if existing {
            return Err(Error::Unsupported);
        }
        let path = dir.join(format!(
            ".quotra-settings-{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        let mut file = create_private(&path).map_err(|_| Error::Io)?;
        let temp = Self { path };
        // Copy the original DACL before putting any settings bytes in the temp
        // file; inheriting a permissive directory DACL would leak settings.
        #[cfg(windows)]
        if existing {
            copy_settings_dacl(target, &temp.path)?;
        }
        #[cfg(not(windows))]
        let _ = target;
        file.write_all(bytes).map_err(|_| Error::Io)?;
        file.sync_all().map_err(|_| Error::Io)?;
        Ok(temp)
    }
    fn write(dir: &Path, prefix: &str, bytes: &[u8]) -> Result<Self, Error> {
        let path = dir.join(format!("{prefix}{}.tmp", uuid::Uuid::new_v4().simple()));
        let mut file = create_private(&path).map_err(|_| Error::Io)?;
        let temp = Self { path };
        file.write_all(bytes).map_err(|_| Error::Io)?;
        file.sync_all().map_err(|_| Error::Io)?;
        Ok(temp)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(windows)]
fn copy_settings_dacl(source: &Path, target: &Path) -> Result<(), Error> {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr};
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetFileSecurityW(
            name: *const u16,
            info: u32,
            descriptor: *mut c_void,
            length: u32,
            needed: *mut u32,
        ) -> i32;
        fn SetFileSecurityW(name: *const u16, info: u32, descriptor: *const c_void) -> i32;
    }
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut needed = 0u32;
    unsafe {
        GetFileSecurityW(source.as_ptr(), 4, ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 || needed > 1024 * 1024 {
        return Err(Error::Io);
    }
    // u32 elements ensure proper security-descriptor alignment.
    let mut descriptor = vec![0u32; (needed as usize).div_ceil(4)];
    let ok = unsafe {
        GetFileSecurityW(
            source.as_ptr(),
            4,
            descriptor.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    if ok == 0 {
        return Err(Error::Io);
    }
    let ok = unsafe { SetFileSecurityW(target.as_ptr(), 4, descriptor.as_ptr().cast()) };
    if ok == 0 {
        return Err(Error::Io);
    }
    Ok(())
}

#[cfg(windows)]
fn replace_settings(source: &Path, target: &Path) -> Result<(), Error> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReplaceFileW(
            replaced: *const u16,
            replacement: *const u16,
            backup: *const u16,
            flags: u32,
            exclude: *mut std::ffi::c_void,
            reserved: *mut std::ffi::c_void,
        ) -> i32;
    }
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    // No IGNORE_MERGE_ERRORS: preserving destination ACL is mandatory.
    let ok = unsafe {
        ReplaceFileW(
            target.as_ptr(),
            source.as_ptr(),
            ptr::null(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(Error::Io)
    } else {
        Ok(())
    }
}
#[cfg(not(windows))]
fn replace_settings(_: &Path, _: &Path) -> Result<(), Error> {
    // A POSIX chmod is insufficient to preserve arbitrary ACLs/ownership.
    Err(Error::Unsupported)
}
#[cfg(windows)]
fn replace_sample(source: &Path, target: &Path) -> Result<(), Error> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), 0x1 | 0x8) } == 0 {
        Err(Error::Io)
    } else {
        Ok(())
    }
}
#[cfg(not(windows))]
fn replace_sample(source: &Path, target: &Path) -> Result<(), Error> {
    fs::rename(source, target).map_err(|_| Error::Io)
}

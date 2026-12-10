//! Opt-in read-only credential discovery. No token refresh, writes or network I/O.
use crate::{
    oauth::{self, Credential},
    usage::CredentialSource,
    Error,
};
use std::{
    fs::{File, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
};

/// Maximum bytes read from a credential file, independent of metadata claims.
pub const MAX_CREDENTIAL_BYTES: u64 = 1024 * 1024;

/// Supplies a fresh absolute file path for each read. Implementations must be trusted.
pub trait CredentialPathProvider {
    fn credential_path(&mut self) -> Result<PathBuf, Error>;
}

/// A caller-selected absolute file, e.g. an isolated test fixture.
pub struct ExplicitPath(pub PathBuf);
impl CredentialPathProvider for ExplicitPath {
    fn credential_path(&mut self) -> Result<PathBuf, Error> {
        Ok(self.0.clone())
    }
}

/// Injectable inputs to original process → Windows user → Windows machine → default
/// discovery. `variables` are used for %NAME% expansion; values are never logged.
/// The supplied profile must be absolute. Relative config directories use it as base.
#[derive(Clone, Default)]
pub struct DiscoveryInputs {
    pub profile: PathBuf,
    pub process: Option<String>,
    pub user: Option<String>,
    pub machine: Option<String>,
    pub variables: Vec<(String, String)>,
}
impl CredentialPathProvider for DiscoveryInputs {
    fn credential_path(&mut self) -> Result<PathBuf, Error> {
        discover(self)
    }
}

/// Resolve a single Claude Code file, without checking for its existence. An
/// explicitly configured but missing or invalid directory never falls back.
pub fn discover(inputs: &DiscoveryInputs) -> Result<PathBuf, Error> {
    if !safe_absolute(&inputs.profile) {
        return Err(Error::UnsafeCredentialFile);
    }
    let configured = [&inputs.process, &inputs.user, &inputs.machine]
        .into_iter()
        .filter_map(|v| v.as_deref())
        .find(|s| !s.trim().is_empty());
    let home = match configured {
        None => inputs.profile.join(".claude"),
        Some(value) => {
            let expanded = expand_percent(value.trim(), &inputs.variables);
            if expanded.contains('\0') {
                return Err(Error::UnsafeCredentialFile);
            }
            let path = if expanded.starts_with("~/") || expanded.starts_with("~\\") {
                inputs.profile.join(&expanded[2..])
            } else {
                let path = Path::new(&expanded);
                if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    inputs.profile.join(path)
                }
            };
            path
        }
    };
    // Match GetFullPath's lexical dot-segment normalization without accessing disk.
    let path = normalize_absolute(&home).join(".credentials.json");
    if !safe_absolute(&path) {
        return Err(Error::UnsafeCredentialFile);
    }
    Ok(path)
}

fn normalize_absolute(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => (),
            Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

fn expand_percent(value: &str, variables: &[(String, String)]) -> String {
    let mut result = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        result.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            result.push_str(&rest[start..]);
            return result;
        };
        let name = &after[..end];
        if let Some((_, val)) = variables.iter().find(|(key, _)| {
            if cfg!(windows) {
                key.eq_ignore_ascii_case(name)
            } else {
                key == name
            }
        }) {
            result.push_str(val);
        } else {
            result.push('%');
            result.push_str(name);
            result.push('%');
        }
        rest = &after[end + 1..];
    }
    result.push_str(rest);
    result
}

/// Process/Windows registry discovery, re-evaluated on every source read. Creating
/// this value is inert. The system profile is obtained from USERPROFILE (HOME on
/// non-Windows); it is not a Windows Known Folder API lookup.
pub struct SystemPaths;
impl CredentialPathProvider for SystemPaths {
    fn credential_path(&mut self) -> Result<PathBuf, Error> {
        let profile = if cfg!(windows) {
            std::env::var_os("USERPROFILE")
        } else {
            std::env::var_os("HOME")
        }
        .map(PathBuf::from)
        .ok_or(Error::UnsafeCredentialFile)?;
        let process = match std::env::var("CLAUDE_CONFIG_DIR") {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => None,
            Err(_) => return Err(Error::UnsafeCredentialFile),
        };
        let blank = process.as_ref().is_none_or(|v| v.trim().is_empty());
        #[cfg(windows)]
        let (user, machine) = if blank {
            let user = windows_registry::config(false)?;
            let machine = if user.as_ref().is_none_or(|v| v.trim().is_empty()) {
                windows_registry::config(true)?
            } else {
                None
            };
            (user, machine)
        } else {
            (None, None)
        };
        #[cfg(not(windows))]
        let (user, machine) = {
            let _ = blank;
            (None, None)
        };
        // Expand only referenced variables; do not copy the entire environment.
        let configured = [&process, &user, &machine]
            .into_iter()
            .filter_map(|v| v.as_deref())
            .find(|v| !v.trim().is_empty())
            .unwrap_or("");
        let mut variables = Vec::new();
        let mut rest = configured;
        while let Some(start) = rest.find('%') {
            let after = &rest[start + 1..];
            let Some(end) = after.find('%') else { break };
            let key = &after[..end];
            if !key.is_empty() && !key.contains('=') && !key.contains('\0') {
                match std::env::var(key) {
                    Ok(value) => variables.push((key.to_owned(), value)),
                    Err(std::env::VarError::NotPresent) => (),
                    Err(_) => return Err(Error::UnsafeCredentialFile),
                }
            }
            rest = &after[end + 1..];
        }
        discover(&DiscoveryInputs {
            profile,
            process,
            user,
            machine,
            variables,
        })
    }
}

#[cfg(windows)]
mod windows_registry {
    use super::Error;
    use std::{ffi::c_void, ptr};
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            key: isize,
            subkey: *const u16,
            name: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            size: *mut u32,
        ) -> i32;
    }
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    pub(super) fn config(machine: bool) -> Result<Option<String>, Error> {
        let key = if machine {
            0x80000002u32 as i32 as isize
        } else {
            0x80000001u32 as i32 as isize
        };
        let path = wide(if machine {
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"
        } else {
            "Environment"
        });
        let name = wide("CLAUDE_CONFIG_DIR");
        // REG_SZ or REG_EXPAND_SZ, without expansion (performed against process environment later).
        let mut bytes = 32768u32;
        let mut buf = vec![0u16; bytes as usize / 2];
        let status = unsafe {
            RegGetValueW(
                key,
                path.as_ptr(),
                name.as_ptr(),
                0x00000006 | 0x10000000,
                ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status == 2 {
            return Ok(None);
        }
        if status != 0 || bytes as usize > buf.len() * 2 || bytes & 1 != 0 {
            return Err(Error::UnsafeCredentialFile);
        }
        let len = bytes as usize / 2;
        let slice = &buf[..len];
        let end = slice.iter().position(|c| *c == 0).unwrap_or(slice.len());
        if slice[end..].iter().any(|c| *c != 0) {
            return Err(Error::UnsafeCredentialFile);
        }
        String::from_utf16(&slice[..end])
            .map(Some)
            .map_err(|_| Error::UnsafeCredentialFile)
    }
}

fn safe_absolute(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        // Refuse UNC and device/verbatim namespaces, including named pipes.
        if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        {
            return false;
        }
        // Win32 treats device names as devices even inside a disk path, and
        // colon in a component selects an alternate data stream. Reject both
        // before opening so a "file" cannot become a device or named stream.
        for component in path.components() {
            if let Component::Normal(part) = component {
                let part = part.to_string_lossy();
                if part.contains(':') || part.ends_with([' ', '.']) {
                    return false;
                }
                let stem = part.split('.').next().unwrap_or("").trim_end_matches(' ');
                if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
                    .iter()
                    .any(|name| stem.eq_ignore_ascii_case(name))
                {
                    return false;
                }
                let upper = stem.to_ascii_uppercase();
                if let Some(number) = upper
                    .strip_prefix("COM")
                    .or_else(|| upper.strip_prefix("LPT"))
                {
                    if matches!(
                        number,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    ) {
                        return false;
                    }
                }
            }
        }
    }
    true
}

fn open_regular(path: &Path) -> Result<File, Error> {
    if !safe_absolute(path) {
        return Err(Error::UnsafeCredentialFile);
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Error::NotConnected
        } else {
            Error::UnsafeCredentialFile
        }
    })?;
    let metadata = file.metadata().map_err(|_| Error::UnsafeCredentialFile)?;
    if !metadata.is_file() {
        return Err(Error::UnsafeCredentialFile);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(Error::UnsafeCredentialFile);
        }
    }
    Ok(file)
}

/// Read-only, byte-bounded adapter. A new path is resolved on every call. The
/// returned credential carries an opaque file identity and content digest so
/// `fetch_read_only_checked` can reject changed files even when tokens match.
pub struct FileCredentialSource<P> {
    paths: P,
}
impl<P> FileCredentialSource<P> {
    pub fn new(paths: P) -> Self {
        Self { paths }
    }
}
impl<P: CredentialPathProvider> CredentialSource for FileCredentialSource<P> {
    fn read_credential(&mut self) -> Result<Credential, Error> {
        let path = self.paths.credential_path()?;
        let mut file = open_regular(&path)?;
        let before = file.metadata().map_err(|_| Error::UnsafeCredentialFile)?;
        if before.len() > MAX_CREDENTIAL_BYTES {
            return Err(Error::InvalidCredential);
        }
        let handle = same_file::Handle::from_file(
            file.try_clone().map_err(|_| Error::UnsafeCredentialFile)?,
        )
        .map_err(|_| Error::UnsafeCredentialFile)?;
        let mut bytes = Vec::new();
        file.by_ref()
            .take(MAX_CREDENTIAL_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::UnsafeCredentialFile)?;
        if bytes.len() as u64 > MAX_CREDENTIAL_BYTES {
            return Err(Error::InvalidCredential);
        }
        let after = file.metadata().map_err(|_| Error::UnsafeCredentialFile)?;
        let mut current = open_regular(&path)?;
        let current_handle = same_file::Handle::from_file(
            current
                .try_clone()
                .map_err(|_| Error::UnsafeCredentialFile)?,
        )
        .map_err(|_| Error::UnsafeCredentialFile)?;
        if handle != current_handle {
            return Err(Error::AccountChanged);
        }
        let mut verify = Vec::new();
        current
            .by_ref()
            .take(MAX_CREDENTIAL_BYTES + 1)
            .read_to_end(&mut verify)
            .map_err(|_| Error::UnsafeCredentialFile)?;
        let verified = current
            .metadata()
            .map_err(|_| Error::UnsafeCredentialFile)?;
        let final_handle = same_file::Handle::from_file(open_regular(&path)?)
            .map_err(|_| Error::UnsafeCredentialFile)?;
        let modified = before.modified().map_err(|_| Error::UnsafeCredentialFile)?;
        if before.len() != after.len()
            || after.len() != bytes.len() as u64
            || verified.len() != bytes.len() as u64
            || modified != after.modified().map_err(|_| Error::UnsafeCredentialFile)?
            || modified
                != verified
                    .modified()
                    .map_err(|_| Error::UnsafeCredentialFile)?
            || bytes != verify
            || handle != final_handle
            || self.paths.credential_path()? != path
        {
            return Err(Error::AccountChanged);
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| Error::InvalidCredential)?;
        let mut credential =
            oauth::parse_credential(text.strip_prefix('\u{feff}').unwrap_or(text))?;
        credential.bind_file(path, handle, &bytes);
        Ok(credential)
    }
}

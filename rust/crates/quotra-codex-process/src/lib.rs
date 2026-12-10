//! Explicit-input discovery and fail-closed, job-contained Windows execution.
//! No environment, package, process, filesystem or credential access at construction.
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct Package {
    pub name: String,
    pub location: PathBuf,
}

/// All roots and PATH entries are supplied by the caller, never read implicitly.
#[derive(Default)]
pub struct Discovery {
    pub local_roots: Vec<PathBuf>,
    pub path_entries: Vec<PathBuf>,
}

pub trait Packages {
    fn packages(&self) -> io::Result<Vec<Package>>;
}
impl<F: Fn() -> io::Result<Vec<Package>>> Packages for F {
    fn packages(&self) -> io::Result<Vec<Package>> {
        self()
    }
}

/// C# order: each bundle root, PATH, then packages. Individual metadata errors
/// are returned, not silently interpreted as a missing CLI.
pub fn discover(input: &Discovery, packages: &impl Packages) -> io::Result<Option<PathBuf>> {
    for root in &input.local_roots {
        let dir = root.join("OpenAI").join("Codex").join("bin");
        let entries = match std::fs::read_dir(&dir) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let mut best = None;
        for entry in entries {
            let entry = entry?;
            if !std::fs::metadata(entry.path())?.is_dir() {
                continue;
            }
            let file = entry.path().join("codex.exe");
            if let Some(m) = file_metadata(&file)? {
                let key = (m.modified()?, file.clone());
                if best.as_ref().is_none_or(|old| &key > old) {
                    best = Some(key);
                }
            }
        }
        if let Some((_, file)) = best {
            return Ok(Some(file));
        }
    }
    for entry in &input.path_entries {
        // Quotes are accepted only as a single enclosing pair, never trim arbitrary
        // embedded quotes. WindowsApps aliases may start the GUI, not the CLI.
        let entry = unquote(entry);
        if entry.as_os_str().is_empty()
            || entry.to_string_lossy().trim().is_empty()
            || is_windows_apps(&entry.to_string_lossy())
        {
            continue;
        }
        let file = entry.join("codex.exe");
        if file_metadata(&file)?.is_some() {
            return Ok(Some(file));
        }
    }
    for package in packages.packages()? {
        if !package.name.to_ascii_lowercase().contains("codex") {
            continue;
        }
        for relative in [
            "app/resources/codex.exe",
            "resources/codex.exe",
            "app/resources/bin/codex.exe",
            "bin/codex.exe",
        ] {
            let file = package.location.join(relative);
            if file_metadata(&file)?.is_some() {
                return Ok(Some(file));
            }
        }
    }
    Ok(None)
}
#[cfg(windows)]
fn unquote(path: &Path) -> PathBuf {
    use std::{
        ffi::OsString,
        os::windows::ffi::{OsStrExt, OsStringExt},
    };
    let v: Vec<u16> = path.as_os_str().encode_wide().collect();
    if v.len() >= 2 && v[0] == 34 && v[v.len() - 1] == 34 {
        OsString::from_wide(&v[1..v.len() - 1]).into()
    } else {
        path.to_owned()
    }
}
#[cfg(unix)]
fn unquote(path: &Path) -> PathBuf {
    use std::{
        ffi::OsString,
        os::unix::ffi::{OsStrExt, OsStringExt},
    };
    let v = path.as_os_str().as_bytes();
    if v.len() >= 2 && v[0] == 34 && v[v.len() - 1] == 34 {
        OsString::from_vec(v[1..v.len() - 1].to_vec()).into()
    } else {
        path.to_owned()
    }
}
#[cfg(not(any(windows, unix)))]
fn unquote(path: &Path) -> PathBuf {
    path.to_owned()
}
fn is_windows_apps(s: &str) -> bool {
    let norm = s.trim_end_matches(['/', '\\']).replace('/', "\\");
    let mut parts = norm.rsplit('\\');
    parts
        .next()
        .is_some_and(|p| p.eq_ignore_ascii_case("WindowsApps"))
        && parts
            .next()
            .is_some_and(|p| p.eq_ignore_ascii_case("Microsoft"))
}
fn file_metadata(path: &Path) -> io::Result<Option<std::fs::Metadata>> {
    match std::fs::metadata(path) {
        Ok(m) => Ok(m.is_file().then_some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Actual WinRT current-user package enumeration. Never called by discovery
/// unless explicitly passed as its Packages implementation.
#[cfg(windows)]
pub struct WindowsPackages;
#[cfg(windows)]
impl Packages for WindowsPackages {
    fn packages(&self) -> io::Result<Vec<Package>> {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        use windows::{core::HSTRING, Management::Deployment::PackageManager};
        let convert = |e: windows::core::Error| io::Error::other(e.to_string());
        let manager = PackageManager::new().map_err(convert)?;
        let collection = manager
            .FindPackagesByUserSecurityId(&HSTRING::new())
            .map_err(convert)?;
        let iter = collection.First().map_err(convert)?;
        let mut result = Vec::new();
        while iter.HasCurrent().map_err(convert)? {
            let package = iter.Current().map_err(convert)?;
            let name = package
                .Id()
                .and_then(|id| id.Name())
                .map_err(convert)?
                .to_string();
            if name.to_ascii_lowercase().contains("codex") {
                let location = package
                    .InstalledLocation()
                    .and_then(|folder| folder.Path())
                    .map_err(convert)?;
                result.push(Package {
                    name,
                    location: OsString::from_wide(&location).into(),
                });
            }
            iter.MoveNext().map_err(convert)?;
        }
        Ok(result)
    }
}

pub mod rpc;

#[cfg(windows)]
pub mod process;

/// Experimental fixture probes, not a subprocess transport.
#[cfg(all(windows, feature = "fixture"))]
pub mod overlapped_fixture;

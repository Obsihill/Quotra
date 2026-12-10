//! Explicit persistence services for Quotra. No operation runs on construction.
//! See README for format, consistency and security limitations.

mod atomic;
pub mod history;
pub mod settings;
pub mod startup;

pub use quotra_core::{UsageHistory, UsagePoint, UsageWindow};
pub use quotra_platform::settings::{ThemeMode, WidgetSettings};

use std::{io, path::PathBuf};

/// Resolve the source application's files. No directories or files are touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub settings: PathBuf,
    pub history: PathBuf,
}
impl AppPaths {
    pub fn from_local_app_data(root: impl Into<PathBuf>) -> Self {
        let base = root.into().join("Quotra");
        Self {
            settings: base.join("winui-settings.json"),
            history: base.join("usage-history.json"),
        }
    }
    /// Resolve the Windows known folder, matching Environment.SpecialFolder.LocalApplicationData.
    /// This only resolves a path; it does not read or create settings or history.
    #[cfg(windows)]
    pub fn from_windows_known_folder() -> io::Result<Self> {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt, ptr};
        use windows_sys::Win32::{
            System::Com::CoTaskMemFree,
            UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath},
        };
        let mut raw = ptr::null_mut();
        let result =
            unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, ptr::null_mut(), &mut raw) };
        if result < 0 {
            // The shell can return an allocation even when the HRESULT fails.
            if !raw.is_null() {
                unsafe { CoTaskMemFree(raw.cast()) };
            }
            return Err(io::Error::other(format!(
                "SHGetKnownFolderPath HRESULT {:#010x}",
                result as u32
            )));
        }
        if raw.is_null() {
            return Err(io::Error::other("known folder returned no path"));
        }
        let path = unsafe {
            let mut len = 0;
            while *raw.add(len) != 0 {
                len += 1;
            }
            let path = OsString::from_wide(std::slice::from_raw_parts(raw, len));
            CoTaskMemFree(raw.cast());
            path
        };
        Ok(Self::from_local_app_data(path))
    }
    /// Resolve LOCALAPPDATA as an explicit environment-based alternative.
    /// No directories or files are touched.
    pub fn from_environment() -> io::Result<Self> {
        let root = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is not set"))?;
        Ok(Self::from_local_app_data(root))
    }
}

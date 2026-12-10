//! Explicit, injectable access to HKCU's Run value. No registry I/O is done
//! until a method is called; tests should inject a fake StartupRegistry.
use std::{
    ffi::{OsStr, OsString},
    io,
    path::Path,
};

pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const VALUE_NAME: &str = "Quotra";
pub const RUST_VALUE_NAME: &str = "QuotraRust";

pub trait StartupRegistry {
    fn read(&self) -> io::Result<Option<OsString>>;
    fn write(&self, command: &OsStr) -> io::Result<()>;
    /// Removing an absent value must succeed.
    fn delete(&self) -> io::Result<()>;
}

pub struct StartupRegistration<R> {
    registry: R,
}
impl<R: StartupRegistry> StartupRegistration<R> {
    pub fn new(registry: R) -> Self {
        Self { registry }
    }
    pub fn command(&self) -> io::Result<Option<OsString>> {
        self.registry.read()
    }
    pub fn set_enabled(&self, enabled: bool, executable: Option<&Path>) -> io::Result<()> {
        self.set_command(enabled, executable, "")
    }
    /// Use with a Rust-specific registry value only. Enabling stores `--app`
    /// alone; it does not opt in to live access, Rust credentials, or the shell.
    /// Selecting a matching registry backend remains the caller's responsibility.
    pub fn set_rust_enabled(&self, enabled: bool, executable: Option<&Path>) -> io::Result<()> {
        self.set_command(enabled, executable, " --app")
    }
    fn set_command(&self, enabled: bool, executable: Option<&Path>, args: &str) -> io::Result<()> {
        if !enabled {
            return self.registry.delete();
        }
        let executable = executable
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "executable required"))?;
        if !executable.is_absolute()
            || executable
                .as_os_str()
                .to_string_lossy()
                .contains(['"', '\0'])
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "executable must be an absolute unquoted path without NUL",
            ));
        }
        // Quote the executable as in C#; Rust mode adds its explicit suffix.
        let mut command = OsString::from("\"");
        command.push(executable.as_os_str());
        command.push("\"");
        command.push(args);
        self.registry.write(&command)
    }
    pub fn registry(&self) -> &R {
        &self.registry
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{
        os::windows::ffi::{OsStrExt, OsStringExt},
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS},
        System::Registry::{
            RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
            RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE,
            REG_OPTION_NON_VOLATILE, REG_SZ,
        },
    };

    /// Real per-user Windows registry backend; explicitly invoking it accesses HKCU.
    #[derive(Debug, Clone, Copy, Default)]
    pub struct WindowsStartupRegistry;
    /// Rust widget value only; never touches the original Quotra value.
    #[derive(Debug, Clone, Copy, Default)]
    pub struct WindowsRustStartupRegistry;
    struct NamedRegistry(&'static str);

    fn wide(s: &OsStr) -> io::Result<Vec<u16>> {
        let mut value: Vec<u16> = s.encode_wide().collect();
        if value.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "embedded NUL"));
        }
        value.push(0);
        Ok(value)
    }
    fn status(code: u32) -> io::Result<()> {
        if code == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }
    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
    fn open(access: u32, create: bool) -> io::Result<Option<Key>> {
        let path = wide(OsStr::new(RUN_KEY))?;
        let mut handle: HKEY = ptr::null_mut();
        let code = unsafe {
            if create {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    path.as_ptr(),
                    0,
                    ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    access,
                    ptr::null(),
                    &mut handle,
                    ptr::null_mut(),
                )
            } else {
                RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, access, &mut handle)
            }
        };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        status(code)?;
        Ok(Some(Key(handle)))
    }
    impl StartupRegistry for NamedRegistry {
        fn read(&self) -> io::Result<Option<OsString>> {
            let Some(key) = open(KEY_QUERY_VALUE, false)? else {
                return Ok(None);
            };
            let name = wide(OsStr::new(self.0))?;
            // Retry if a concurrent writer changes the value between queries.
            for _ in 0..8 {
                let mut kind = 0;
                let mut bytes = 0;
                let code = unsafe {
                    RegQueryValueExW(
                        key.0,
                        name.as_ptr(),
                        ptr::null(),
                        &mut kind,
                        ptr::null_mut(),
                        &mut bytes,
                    )
                };
                if code == ERROR_FILE_NOT_FOUND {
                    return Ok(None);
                }
                status(code)?;
                if kind != REG_SZ || bytes > 1_048_576 || bytes % 2 != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid registry command type or length",
                    ));
                }
                let mut data = vec![0u16; (bytes as usize).div_ceil(2)];
                let code = unsafe {
                    RegQueryValueExW(
                        key.0,
                        name.as_ptr(),
                        ptr::null(),
                        &mut kind,
                        data.as_mut_ptr().cast(),
                        &mut bytes,
                    )
                };
                if code == ERROR_MORE_DATA {
                    continue;
                }
                if code == ERROR_FILE_NOT_FOUND {
                    return Ok(None);
                }
                status(code)?;
                if kind != REG_SZ || bytes % 2 != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid registry command",
                    ));
                }
                data.truncate(bytes as usize / 2);
                if data.last() == Some(&0) {
                    data.pop();
                }
                if data.contains(&0) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "embedded NUL in registry command",
                    ));
                }
                return Ok(Some(OsString::from_wide(&data)));
            }
            Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "registry value changed repeatedly",
            ))
        }
        fn write(&self, command: &OsStr) -> io::Result<()> {
            let key = open(KEY_SET_VALUE, true)?
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "run key not found"))?;
            let name = wide(OsStr::new(self.0))?;
            let value = wide(command)?;
            let bytes =
                u32::try_from(value.len().checked_mul(2).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "command too long")
                })?)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "command too long"))?;
            status(unsafe {
                RegSetValueExW(
                    key.0,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    value.as_ptr().cast(),
                    bytes,
                )
            })
        }
        fn delete(&self) -> io::Result<()> {
            let Some(key) = open(KEY_SET_VALUE, false)? else {
                return Ok(());
            };
            let name = wide(OsStr::new(self.0))?;
            let code = unsafe { RegDeleteValueW(key.0, name.as_ptr()) };
            if code == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                status(code)
            }
        }
    }
    impl StartupRegistry for WindowsStartupRegistry {
        fn read(&self) -> io::Result<Option<OsString>> { NamedRegistry(VALUE_NAME).read() }
        fn write(&self, command: &OsStr) -> io::Result<()> { NamedRegistry(VALUE_NAME).write(command) }
        fn delete(&self) -> io::Result<()> { NamedRegistry(VALUE_NAME).delete() }
    }
    impl StartupRegistry for WindowsRustStartupRegistry {
        fn read(&self) -> io::Result<Option<OsString>> { NamedRegistry(RUST_VALUE_NAME).read() }
        fn write(&self, command: &OsStr) -> io::Result<()> { NamedRegistry(RUST_VALUE_NAME).write(command) }
        fn delete(&self) -> io::Result<()> { NamedRegistry(RUST_VALUE_NAME).delete() }
    }
}
#[cfg(windows)]
pub use windows::{WindowsStartupRegistry, WindowsRustStartupRegistry};

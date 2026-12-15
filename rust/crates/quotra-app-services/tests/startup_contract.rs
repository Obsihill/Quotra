//! Synthetic startup contract tests. No Windows registry or executable is used.
use quotra_app_services::startup::{
    StartupRegistration, StartupRegistry, RUST_VALUE_NAME, VALUE_NAME,
};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct State {
    values: BTreeMap<&'static str, OsString>,
    writes: usize,
    deletes: usize,
}

struct FakeRegistry {
    name: &'static str,
    state: Arc<Mutex<State>>,
}

impl StartupRegistry for FakeRegistry {
    fn read(&self) -> io::Result<Option<OsString>> {
        Ok(self.state.lock().unwrap().values.get(self.name).cloned())
    }
    fn write(&self, value: &OsStr) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.writes += 1;
        state.values.insert(self.name, value.to_os_string());
        Ok(())
    }
    fn delete(&self) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.deletes += 1;
        state.values.remove(self.name);
        Ok(())
    }
}

fn fake(name: &'static str, state: &Arc<Mutex<State>>) -> StartupRegistration<FakeRegistry> {
    StartupRegistration::new(FakeRegistry {
        name,
        state: Arc::clone(state),
    })
}

fn synthetic_paths() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        vec![
            PathBuf::from(r"C:\Apps\Quotra.exe"),
            PathBuf::from(r"C:\Program Files\Quotra 테스트\Quotra Rust.exe"),
            PathBuf::from(r"\\server\share name\Quotra Rust.exe"),
        ]
    }
    #[cfg(not(windows))]
    {
        vec![
            PathBuf::from("/synthetic/Quotra.exe"),
            PathBuf::from("/synthetic/Quotra 테스트/Quotra Rust.exe"),
        ]
    }
}

fn expected_command(exe: &Path, suffix: &str) -> OsString {
    let mut result = OsString::from("\"");
    result.push(exe.as_os_str());
    result.push("\"");
    result.push(suffix);
    result
}

// Exercise the Windows command-line decoder, not the registry, process creation,
// widget, or UI. This is a parser check, not an OS logon/launcher integration test.
#[cfg(windows)]
fn windows_arguments(command: &OsStr) -> Vec<OsString> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW};

    let command: Vec<u16> = command.encode_wide().chain([0]).collect();
    let mut count = 0;
    let arguments = unsafe { CommandLineToArgvW(command.as_ptr(), &mut count) };
    assert!(!arguments.is_null(), "CommandLineToArgvW failed");
    struct Allocation(*mut core::ffi::c_void);
    impl Drop for Allocation {
        fn drop(&mut self) {
            unsafe { LocalFree(self.0) };
        }
    }
    let _allocation = Allocation(arguments.cast());
    let mut result = Vec::new();
    for index in 0..count as usize {
        let start = unsafe { *arguments.add(index) };
        assert!(!start.is_null());
        let mut length = 0;
        while unsafe { *start.add(length) } != 0 {
            length += 1;
        }
        let value = unsafe { std::slice::from_raw_parts(start, length) };
        result.push(OsString::from_wide(value));
    }
    result
}

#[test]
fn fake_registry_preserves_original_and_rust_launch_is_app_only() {
    let state = Arc::new(Mutex::new(State::default()));
    let original = fake(VALUE_NAME, &state);
    let rust = fake(RUST_VALUE_NAME, &state);
    assert_ne!(VALUE_NAME, RUST_VALUE_NAME);
    // Construction is inert, and the fake has independent values.
    assert_eq!(state.lock().unwrap().writes, 0);
    assert_eq!(state.lock().unwrap().deletes, 0);

    for exe in synthetic_paths() {
        assert!(exe.is_absolute());
        original.set_enabled(true, Some(&exe)).unwrap();
        let original_command = original.command().unwrap().unwrap();
        assert_eq!(original_command, expected_command(&exe, ""));
        rust.set_rust_enabled(true, Some(&exe)).unwrap();
        let rust_command = rust.command().unwrap().unwrap();
        assert_eq!(rust_command, expected_command(&exe, " --app --live --desktop-shell"));
        assert_eq!(original.command().unwrap(), Some(original_command.clone()));

        #[cfg(windows)]
        {
            assert_eq!(windows_arguments(&original_command), vec![exe.as_os_str()]);
            assert_eq!(
                windows_arguments(&rust_command),
                vec![exe.as_os_str(), OsStr::new("--app"), OsStr::new("--live"), OsStr::new("--desktop-shell")]
            );
        }
    }

    let before = original.command().unwrap();
    rust.set_rust_enabled(false, None).unwrap();
    rust.set_rust_enabled(false, None).unwrap();
    assert_eq!(rust.command().unwrap(), None);
    assert_eq!(original.command().unwrap(), before);
}

#[test]
fn invalid_rust_paths_never_write_or_change_a_preexisting_value() {
    let state = Arc::new(Mutex::new(State::default()));
    let rust = fake(RUST_VALUE_NAME, &state);
    let valid = synthetic_paths().remove(0);
    rust.set_rust_enabled(true, Some(&valid)).unwrap();
    let before = rust.command().unwrap();
    let writes = state.lock().unwrap().writes;
    let invalid = [
        PathBuf::from("relative.exe"),
        valid.with_file_name("bad\"name.exe"),
        valid.with_file_name("bad\0name.exe"),
    ];
    assert_eq!(
        rust.set_rust_enabled(true, None).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    for path in &invalid {
        assert_eq!(
            rust.set_rust_enabled(true, Some(path)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(rust.command().unwrap(), before);
        assert_eq!(state.lock().unwrap().writes, writes);
    }
}

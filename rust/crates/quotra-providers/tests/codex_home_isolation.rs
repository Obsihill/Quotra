//! Synthetic subprocesses keep environment changes and credentials isolated.
#![cfg(target_os = "linux")]

use chrono::Utc;
use quotra_providers::{codex, http::{Request, Response, Transport}, ProviderError};
use std::{ffi::{CString, OsString}, fs::{self, DirBuilder, File}, io::{self, Read}, os::{fd::FromRawFd, unix::{ffi::{OsStrExt, OsStringExt}, fs::DirBuilderExt}}, path::{Path, PathBuf}, process::Command, sync::{atomic::{AtomicUsize, Ordering}, Mutex}};

const CHILD: &str = "QUOTRA_CODEX_HOME_TEST_CHILD";
static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("quotra-codex-home-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        Self(root)
    }
}
impl Drop for Fixture { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

// Watch the actual trap file, not just the HTTP mock: even an unsuccessful
// fallback open is a security regression. CLOEXEC prevents child interference.
struct OpenWatch(File);
impl OpenWatch {
    fn new(path: &Path) -> Self {
        extern "C" { fn inotify_init1(flags: i32) -> i32; fn inotify_add_watch(fd: i32, path: *const std::os::raw::c_char, mask: u32) -> i32; }
        let fd = unsafe { inotify_init1(0o4000 | 0o2000000) }; // NONBLOCK | CLOEXEC
        assert!(fd >= 0, "inotify_init1: {}", io::Error::last_os_error());
        let file = unsafe { File::from_raw_fd(fd) };
        let path = CString::new(path.as_os_str().as_bytes()).unwrap();
        assert!(unsafe { inotify_add_watch(fd, path.as_ptr(), 0x20) } >= 0, "inotify_add_watch: {}", io::Error::last_os_error()); // IN_OPEN
        Self(file)
    }
    fn opened(&mut self) -> bool {
        let mut events = [0u8; 4096];
        match self.0.read(&mut events) {
            Ok(n) => n > 0,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
            Err(e) => panic!("inotify read: {e}"),
        }
    }
}

#[derive(Default)]
struct FakeHttp(Mutex<Vec<String>>);
impl Transport for FakeHttp {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        self.0.lock().unwrap().push(request.bearer.to_owned());
        Ok(Response { status: 200, body: r#"{"used_percent":10,"window_minutes":10080}"#.into() })
    }
}
fn write_auth(dir: &Path, token: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("auth.json"), format!(r#"{{"tokens":{{"access_token":"{token}","account_id":"synthetic-account"}}}}"#)).unwrap();
}

#[test]
fn codex_home_subprocess_isolation() {
    if let Ok(mode) = std::env::var(CHILD) {
        assert_eq!(std::env::var_os("HOME"), Some(std::env::temp_dir().join("home").into_os_string()), "child HOME must be isolated");
        assert!(matches!(mode.as_str(), "nonunicode" | "absent" | "empty" | "whitespace" | "absolute" | "relative" | "tilde" | "expanded"));
        let http = FakeHttp::default();
        let result = codex::fetch(&http, "http://127.0.0.1:9", None, Utc::now());
        let calls = http.0.lock().unwrap();
        if mode == "nonunicode" {
            let error = codex::auth_path().unwrap_err().to_string();
            assert_eq!(error, "CODEX_HOME is not valid Unicode");
            assert_eq!(result.detail, error);
            assert!(result.status == codex::FetchStatus::NoCredential);
            assert!(calls.is_empty(), "unexpected HTTP request");
        } else {
            let expected = if matches!(mode.as_str(), "absent" | "empty" | "whitespace") { "synthetic-default" } else { "synthetic-custom" };
            assert!(result.status == codex::FetchStatus::Ok);
            assert_eq!(calls.as_slice(), [expected]);
        }
        return;
    }
    let f = Fixture::new();
    let home = f.0.join("home");
    let default = home.join(".codex");
    let custom = home.join("custom");
    write_auth(&default, "synthetic-default");
    write_auth(&custom, "synthetic-custom");
    let mut nonunicode = f.0.as_os_str().as_bytes().to_vec();
    nonunicode.extend_from_slice(b"/private-invalid-\xff");
    let nonunicode = OsString::from_vec(nonunicode);
    for mode in ["nonunicode", "absent", "empty", "whitespace", "absolute", "relative", "tilde", "expanded"] {
        let mut watch = OpenWatch::new(&default.join("auth.json"));
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "codex_home_subprocess_isolation", "--test-threads=1"])
            .env_clear().env("HOME", &home).env("TMPDIR", &f.0).env(CHILD, mode);
        match mode {
            "nonunicode" => { child.env("CODEX_HOME", &nonunicode); }
            "empty" => { child.env("CODEX_HOME", ""); }
            "whitespace" => { child.env("CODEX_HOME", "   "); }
            "absolute" => { child.env("CODEX_HOME", &custom); }
            "relative" => { child.env("CODEX_HOME", "custom"); }
            "tilde" => { child.env("CODEX_HOME", "~/custom"); }
            "expanded" => { child.env("CODEX_HOME", "%QUOTRA_TEST_CUSTOM%").env("QUOTRA_TEST_CUSTOM", &custom); }
            _ => {}
        }
        let output = child.output().unwrap();
        assert!(output.status.success(), "{mode}: {} {}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"), "{mode}: child test did not run");
        assert_eq!(watch.opened(), matches!(mode, "absent" | "empty" | "whitespace"), "{mode}: unexpected default auth open");
    }
}

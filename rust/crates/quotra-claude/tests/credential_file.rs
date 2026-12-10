use quotra_claude::{
    credential_file::{
        discover, CredentialPathProvider, DiscoveryInputs, ExplicitPath, FileCredentialSource,
        MAX_CREDENTIAL_BYTES,
    },
    usage::{self, CredentialSource, UsageBackoff, UsageResponse, UsageTransport},
    Error,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from(std::env::var_os("TMPDIR").expect("isolated TMPDIR required"));
        for _ in 0..100 {
            let path = root.join(format!(
                "quotra-credential-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("scratch directory: {e}"),
            }
        }
        panic!("scratch directory collision");
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
const CREDENTIAL: &str = r#"{"claudeAiOauth":{"accessToken":"synthetic-access","refreshToken":"synthetic-refresh","subscriptionType":"max","scopes":["user:profile"]}}"#;
fn read(path: &Path) -> Result<quotra_claude::oauth::Credential, Error> {
    FileCredentialSource::new(ExplicitPath(path.to_path_buf())).read_credential()
}

#[test]
fn discovery_priority_is_explicit_and_no_missing_fallback_occurs() {
    let f = Fixture::new();
    let mut inputs = DiscoveryInputs {
        profile: f.0.clone(),
        process: Some("  process  ".into()),
        user: Some("user".into()),
        machine: Some("machine".into()),
        variables: vec![],
    };
    for (expected, change) in [("process", 0), ("user", 1), ("machine", 2), (".claude", 3)] {
        match change {
            1 => inputs.process = Some("  ".into()),
            2 => inputs.user = None,
            3 => inputs.machine = None,
            _ => (),
        }
        assert_eq!(
            discover(&inputs).unwrap(),
            f.0.join(expected).join(".credentials.json")
        );
    }
    fs::create_dir(f.file(".claude")).unwrap();
    fs::write(f.file(".claude").join(".credentials.json"), CREDENTIAL).unwrap();
    inputs.process = Some("not-found".into());
    assert_eq!(
        FileCredentialSource::new(inputs)
            .read_credential()
            .unwrap_err(),
        Error::NotConnected
    );
}

#[test]
fn discovery_expands_profile_relative_and_environment_values() {
    let f = Fixture::new();
    let mut i = DiscoveryInputs {
        profile: f.0.clone(),
        process: Some(" ~/code ".into()),
        variables: vec![("SYNTH_HOME".into(), "fixture".into())],
        ..Default::default()
    };
    assert_eq!(
        discover(&i).unwrap(),
        f.file("code").join(".credentials.json")
    );
    i.process = Some("%SYNTH_HOME%/code".into());
    assert_eq!(
        discover(&i).unwrap(),
        f.file("fixture").join("code").join(".credentials.json")
    );
    i.process = Some("one/../two/./nested".into());
    assert_eq!(
        discover(&i).unwrap(),
        f.file("two").join("nested").join(".credentials.json")
    );
    i.process = Some(f.file("absolute").to_string_lossy().into_owned());
    assert_eq!(
        discover(&i).unwrap(),
        f.file("absolute").join(".credentials.json")
    );
    i.process = Some("bad\0path".into());
    assert_eq!(discover(&i), Err(Error::UnsafeCredentialFile));
    i.profile = PathBuf::from("relative");
    assert_eq!(discover(&i), Err(Error::UnsafeCredentialFile));
}

#[test]
fn bounded_read_rejects_bad_files_and_redacts_secrets() {
    let f = Fixture::new();
    let file = f.file("credential.json");
    assert_eq!(read(&file).unwrap_err(), Error::NotConnected);
    assert_eq!(read(&f.0).unwrap_err(), Error::UnsafeCredentialFile);
    assert_eq!(
        read(Path::new("relative.json")).unwrap_err(),
        Error::UnsafeCredentialFile
    );
    fs::write(&file, CREDENTIAL).unwrap();
    let c = read(&file).unwrap();
    assert_eq!(c.access_token(), "synthetic-access");
    assert!(!format!("{c:?}").contains("synthetic-"));
    fs::write(&file, format!("\u{feff}{CREDENTIAL}")).unwrap();
    assert!(read(&file).is_ok());
    fs::write(&file, b"{broken").unwrap();
    assert_eq!(read(&file).unwrap_err(), Error::InvalidCredential);
    fs::write(&file, [0xff]).unwrap();
    assert_eq!(read(&file).unwrap_err(), Error::InvalidCredential);
    fs::write(&file, vec![b'x'; MAX_CREDENTIAL_BYTES as usize + 1]).unwrap();
    assert_eq!(read(&file).unwrap_err(), Error::InvalidCredential);
    let valid_at_limit = format!(
        "{}{}",
        CREDENTIAL,
        " ".repeat(MAX_CREDENTIAL_BYTES as usize - CREDENTIAL.len())
    );
    fs::write(&file, valid_at_limit).unwrap();
    assert!(read(&file).is_ok());
}

#[test]
fn symlink_is_rejected_when_platform_supports_creation() {
    let f = Fixture::new();
    let target = f.file("target");
    let link = f.file("link");
    fs::write(&target, CREDENTIAL).unwrap();
    #[cfg(unix)]
    let result = std::os::unix::fs::symlink(&target, &link);
    #[cfg(windows)]
    let result = std::os::windows::fs::symlink_file(&target, &link);
    #[cfg(any(unix, windows))]
    match result {
        Ok(()) => assert_eq!(read(&link).unwrap_err(), Error::UnsafeCredentialFile),
        Err(e)
            if cfg!(windows)
                && (e.kind() == std::io::ErrorKind::PermissionDenied
                    || e.raw_os_error() == Some(1314)) =>
        {
            eprintln!("symlink creation unavailable: {e}")
        }
        Err(e) => panic!("fixture symlink: {e}"),
    }
}

#[cfg(windows)]
#[test]
fn windows_unc_device_stream_and_verbatim_paths_are_rejected_without_opening() {
    for path in [
        r"\\127.0.0.1\fake-share\credentials.json",
        r"\\?\C:\fake\credentials.json",
        r"\\.\pipe\fake-credential",
        r"C:\NUL.txt",
        r"C:\con\file.json",
        r"C:\COM1.txt",
        r"C:\lpt².json",
        r"C:\fake\credentials.json:stream",
        r"C:\fake\credentials.json.",
        r"C:\fake \credentials.json",
    ] {
        assert_eq!(
            read(Path::new(path)).unwrap_err(),
            Error::UnsafeCredentialFile
        );
    }
}

#[derive(Clone)]
struct Dynamic(Arc<Mutex<PathBuf>>);
impl CredentialPathProvider for Dynamic {
    fn credential_path(&mut self) -> Result<PathBuf, Error> {
        Ok(self.0.lock().unwrap().clone())
    }
}
struct Fake<F: FnMut()> {
    change: F,
    calls: usize,
}
impl<F: FnMut()> UsageTransport for Fake<F> {
    fn get_usage(&mut self, endpoint: &str, bearer: &str) -> Result<UsageResponse, Error> {
        assert_eq!(endpoint, usage::USAGE_ENDPOINT);
        assert_eq!(bearer, "synthetic-access");
        self.calls += 1;
        (self.change)();
        Ok(UsageResponse {
            status: 200,
            retry_after: None,
            body: r#"{"seven_day":{"utilization":42}}"#.into(),
        })
    }
}
fn query<P: CredentialPathProvider, F: FnMut()>(
    source: &mut FileCredentialSource<P>,
    change: F,
) -> Result<usage::Snapshot, Error> {
    usage::fetch_read_only_checked(
        source,
        &mut Fake { change, calls: 0 },
        usage::USAGE_ENDPOINT,
        1_800_000_000,
        &mut UsageBackoff::default(),
    )
}

#[test]
fn checked_query_rejects_path_token_content_and_file_replacements() {
    let f = Fixture::new();
    let first = f.file("first");
    let second = f.file("second");
    fs::write(&first, CREDENTIAL).unwrap();
    fs::write(&second, CREDENTIAL).unwrap();
    let selected = Arc::new(Mutex::new(first.clone()));
    let mut source = FileCredentialSource::new(Dynamic(selected.clone()));
    assert!(query(&mut source, || {}).is_ok());
    assert_eq!(
        query(&mut source, || *selected.lock().unwrap() = second.clone()),
        Err(Error::AccountChanged)
    );
    *selected.lock().unwrap() = first.clone();
    assert_eq!(
        query(&mut source, || fs::write(
            &first,
            CREDENTIAL.replace("synthetic-access", "synthetic-other")
        )
        .unwrap()),
        Err(Error::AccountChanged)
    );
    fs::write(&first, CREDENTIAL).unwrap();
    assert_eq!(
        query(&mut source, || fs::write(&first, format!("{CREDENTIAL} "))
            .unwrap()),
        Err(Error::AccountChanged)
    );
    fs::write(&first, CREDENTIAL).unwrap();
    assert_eq!(
        query(&mut source, || {
            fs::remove_file(&first).unwrap();
            fs::rename(&second, &first).unwrap();
        }),
        Err(Error::AccountChanged)
    );
    assert_eq!(
        query(&mut source, || fs::remove_file(&first).unwrap()),
        Err(Error::AccountChanged)
    );
}

#[test]
fn checked_query_rejects_all_custom_endpoints_before_source_or_transport() {
    struct Never;
    impl CredentialPathProvider for Never {
        fn credential_path(&mut self) -> Result<PathBuf, Error> {
            panic!("must not read source")
        }
    }
    let mut source = FileCredentialSource::new(Never);
    let mut transport = Fake {
        calls: 0,
        change: || panic!("must not send"),
    };
    for endpoint in [
        "http://127.0.0.1/",
        "https://api.anthropic.com/api/oauth/usage?test=1",
        "https://evil.invalid/",
        "https://api.anthropic.com@evil.invalid/api/oauth/usage",
        "https://api.anthropic.com/api/oauth/usage\r\nX: injected",
    ] {
        assert_eq!(
            usage::fetch_read_only_checked(
                &mut source,
                &mut transport,
                endpoint,
                1_800_000_000,
                &mut UsageBackoff::default()
            ),
            Err(Error::UnsafeDiagnostic)
        );
    }
    assert_eq!(transport.calls, 0);
}

#[test]
fn changing_path_during_read_fails_closed() {
    struct Flip {
        first: PathBuf,
        second: PathBuf,
        calls: usize,
    }
    impl CredentialPathProvider for Flip {
        fn credential_path(&mut self) -> Result<PathBuf, Error> {
            self.calls += 1;
            Ok(if self.calls == 1 {
                self.first.clone()
            } else {
                self.second.clone()
            })
        }
    }
    let f = Fixture::new();
    let first = f.file("a");
    let second = f.file("b");
    fs::write(&first, CREDENTIAL).unwrap();
    fs::write(&second, CREDENTIAL).unwrap();
    assert_eq!(
        FileCredentialSource::new(Flip {
            first,
            second,
            calls: 0
        })
        .read_credential()
        .unwrap_err(),
        Error::AccountChanged
    );
}

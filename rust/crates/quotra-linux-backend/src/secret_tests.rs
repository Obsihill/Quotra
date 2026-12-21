use super::*;
use std::{
    io::{BufRead, BufReader},
    process::Child,
    sync::atomic::{AtomicUsize, Ordering},
};

static ID: AtomicUsize = AtomicUsize::new(0);

#[test]
fn exact_selectors_and_no_mutation() {
    assert_eq!(selector(COMMAND_CODE_RESOURCE), Some("commandcode"));
    assert_eq!(selector(OPENCODE_RESOURCE), Some("opencode-go"));
    assert_eq!(selector("Quotra.OpenAI.Usage.v1"), Some("openai-credit"));
    assert_eq!(selector("Quotra.commandcode"), None);
    assert!(SecretService.save(COMMAND_CODE_RESOURCE, "fake").is_err());
    assert!(SecretService.delete(OPENCODE_RESOURCE).is_err());
}

struct Kill(Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Tests deliberately require explicit execution in a network-isolated sandbox.
// The two optional paths allow testing extracted Ubuntu packages without
// installing them; production never accepts these loader overrides.
fn test_env() -> Vec<(String, OsString)> {
    ["GI_TYPELIB_PATH", "LD_LIBRARY_PATH"]
        .iter()
        .filter_map(|name| {
            std::env::var_os(format!("QUOTRA_SECRET_TEST_{name}"))
                .map(|value| ((*name).to_owned(), value))
        })
        .collect()
}

fn extra_env(values: &[(String, OsString)]) -> Vec<(&str, &OsStr)> {
    values.iter().map(|(key, value)| (key.as_str(), value.as_os_str())).collect()
}

fn run(case: &str, provider: &str, deadline: Duration) -> Result<Option<String>, Failure> {
    let home = std::env::var_os("HOME").expect("isolated HOME required");
    let address = format!(
        "unix:abstract=quotra_secret_test_{}_{}",
        std::process::id(),
        ID.fetch_add(1, Ordering::Relaxed)
    );
    let mut bus = Kill(Command::new("/usr/bin/dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1", &format!("--address={address}")])
        .env_clear().env("HOME", &home)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().expect("private D-Bus daemon"));
    let mut line = String::new();
    BufReader::new(bus.0.stdout.take().unwrap()).read_line(&mut line).unwrap();
    assert!(line.starts_with(&address), "private bus failed");

    let extra = test_env();
    let mut command = Command::new("/usr/bin/python3");
    command.args(["-I", "-u"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/secret_service_fake.py"))
        .args([case, provider])
        .env_clear().env("HOME", &home).env("DBUS_SESSION_BUS_ADDRESS", &address)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    for (name, value) in &extra { command.env(name, value); }
    let mut service = Kill(command.spawn().expect("synthetic Secret Service"));
    let stdout = service.0.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if tx.send(line.unwrap_or_default()).is_err() { break; }
        }
    });
    assert_eq!(rx.recv_timeout(Duration::from_secs(4)).as_deref(), Ok("ready"));
    let result = lookup(Path::new("/usr/bin/python3"), OsStr::new(&address), provider,
                        deadline, &extra_env(&extra));
    let _ = service.0.kill();
    let _ = service.0.wait();
    reader.join().unwrap();
    let events: Vec<_> = rx.try_iter().collect();
    for event in &events {
        assert!(!event.contains("FORBIDDEN_NON_DH_SESSION"), "sent a non-DH session request");
        assert!(!event.contains("session error"), "synthetic session setup failed");
    }
    let seen = |event: &str| events.iter().any(|line| line == event);
    if case == "unsupported" {
        assert!(seen("EVENT_DH_REJECTED"), "DH rejection scenario was not reached");
    }
    if case == "retag_between" {
        assert!(seen("EVENT_RETAG_BETWEEN") && seen("EVENT_ATTRIBUTE_1"), "retag scenario was not reached");
        assert!(!seen("EVENT_GET_SECRET"), "read after an observable retag");
    }
    if case == "retag_during" || case == "retag_aba" {
        let at = |event: &str| events.iter().position(|line| line == event).expect("event missing");
        assert!(at("EVENT_ATTRIBUTE_1") < at("EVENT_GET_SECRET"));
        assert!(at("EVENT_GET_SECRET") < at("EVENT_RETAG_DURING"));
        assert!(at("EVENT_RETAG_DURING") < at("EVENT_ATTRIBUTE_2"));
    }
    if case == "retag_aba" {
        assert!(seen("EVENT_RETAG_RESTORED"), "ABA restoration was not reached");
    }
    result
}

#[test]
#[ignore = "requires isolated private D-Bus, Python GI, libsecret GI and cryptography"]
fn synthetic_private_bus_cases() {
    let timeout = Duration::from_secs(4);
    for provider in ["commandcode", "opencode-go", "openai-credit"] {
        assert_eq!(run("found", provider, timeout), Ok(Some("synthetic-key".into())));
    }
    assert_eq!(run("missing", "commandcode", timeout), Ok(None));
    assert_eq!(run("attr_extra", "commandcode", timeout), Ok(Some("synthetic-key".into())));
    assert_eq!(run("maxsize", "commandcode", timeout).unwrap().unwrap().len(), 8192);
    assert_eq!(run("newline", "commandcode", timeout), Ok(Some("synthetic-key".into())));
    for (name, expected) in [
        ("locked", Failure::Locked), ("duplicate", Failure::Duplicate),
        ("duplicate_unlocked", Failure::Duplicate), ("duplicate_locked", Failure::Duplicate),
        ("error", Failure::Unavailable), ("owner", Failure::Owner),
        ("owner_locked", Failure::Owner), ("owner_duplicate", Failure::Owner),
        ("owner_secret", Failure::Owner), ("owner_malformed", Failure::Owner),
        ("owner_attr", Failure::Owner), ("owner_attr_after", Failure::Owner),
        ("owner_malformed_attr", Failure::Owner), ("owner_locked_secret", Failure::Owner),
        ("owner_malformed_secret", Failure::Owner), ("owner_session_timeout", Failure::Owner),
        ("unsupported", Failure::Unsupported),
        ("malformed_search", Failure::Unsupported), ("malformed_secret", Failure::Unsupported),
        ("malformed_attrs", Failure::Invalid),
        ("retag_between", Failure::Invalid), ("retag_during", Failure::Invalid),
        ("attr_missing_provider", Failure::Invalid), ("attr_missing_application", Failure::Invalid),
        ("attr_wrong_application", Failure::Invalid), ("attr_wrong_type", Failure::Invalid),
        ("attr_duplicate_key", Failure::Invalid), ("attr_late_missing", Failure::Invalid),
        ("attr_large", Failure::Oversize), ("attr_many", Failure::Oversize),
        ("attr_missing_property", Failure::Unavailable), ("attr_timeout", Failure::Timeout),
        ("late_missing", Failure::Invalid), ("late_replaced", Failure::Invalid),
        ("late_locked", Failure::Locked), ("late_duplicate", Failure::Duplicate),
        ("session_timeout", Failure::Timeout),
        ("session_stalled", Failure::Timeout),
        ("wrong_session", Failure::Unsupported), ("bad_params", Failure::Unsupported),
        ("locked_secret", Failure::Locked), ("bad_ciphertext", Failure::Invalid),
        ("large_ciphertext", Failure::Oversize),
        ("nonutf8", Failure::Invalid), ("oversize", Failure::Oversize),
        ("empty", Failure::Invalid), ("whitespace", Failure::Invalid),
        ("timeout", Failure::Timeout),
    ] {
        assert_eq!(run(name, "commandcode", timeout), Err(expected), "{name}");
    }
    // This deliberately demonstrates the protocol's non-atomic A→B→A limit:
    // both attribute reads observe A even though GetSecret returned B's value.
    assert_eq!(run("retag_aba", "commandcode", timeout), Ok(Some("synthetic-opencode-key".into())));
    // A giant reply can exceed the per-call deadline before its size is known.
    assert!(matches!(run("huge_ciphertext", "commandcode", timeout),
                     Err(Failure::Oversize | Failure::Timeout)));
    let extra = test_env();
    assert_eq!(lookup(Path::new("/usr/bin/python3"), OsStr::new("unix:path=/not-real"),
                      "commandcode", timeout, &extra_env(&extra)), Err(Failure::Unavailable));
    assert_eq!(lookup(Path::new("/not-real"), OsStr::new("unix:path=/not-real"),
                      "commandcode", timeout, &[]), Err(Failure::Unavailable));
    assert_eq!(lookup(Path::new("/usr/bin/python3"), OsStr::new("unix:path=/not-real"),
                      "commandCODE", timeout, &extra_env(&extra)), Err(Failure::Unavailable));
}

#[test]
#[ignore = "requires a separately started private synthetic GNOME keyring"]
fn isolated_real_keyring_fixture() {
    let address = std::env::var("QUOTRA_SYNTHETIC_SECRET_BUS").expect("private fixture address");
    assert!(address.starts_with("unix:abstract=quotra_real_"));
    assert_eq!(std::env::var("DBUS_SESSION_BUS_ADDRESS").as_deref(), Ok(address.as_str()));
    // Exercise the actual production entry point: it clears all loader and
    // debugging variables, so this requires system-visible test-only libsecret.
    assert_eq!(
        SecretService.load(COMMAND_CODE_RESOURCE).ok().flatten().as_deref(),
        Some("synthetic-key")
    );
    assert!(matches!(SecretService.load(OPENCODE_RESOURCE), Ok(None)));
    assert!(matches!(SecretService.load("Quotra.OpenAI.Usage.v1"), Ok(None)));
}

#[test]
#[ignore = "requires isolated private socket, Python GI and libsecret GI"]
fn stalled_bus_authentication_is_killed() {
    use std::os::{linux::net::SocketAddrExt, unix::net::{SocketAddr, UnixListener}};
    let name = format!("quotra_stall_{}_{}", std::process::id(), ID.fetch_add(1, Ordering::Relaxed));
    let addr = SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
    let listener = UnixListener::bind_addr(&addr).unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            if let Ok((_stream, _)) = listener.accept() {
                std::thread::sleep(Duration::from_secs(1));
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let address = format!("unix:abstract={name}");
    let extra = test_env();
    let now = Instant::now();
    assert_eq!(lookup(Path::new("/usr/bin/python3"), OsStr::new(&address), "commandcode",
                      Duration::from_millis(250), &extra_env(&extra)), Err(Failure::Timeout));
    assert!(now.elapsed() < Duration::from_secs(2));
    server.join().unwrap();
}

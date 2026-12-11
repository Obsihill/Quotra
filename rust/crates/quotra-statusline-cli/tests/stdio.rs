use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::Duration,
};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = PathBuf::from(
            std::env::var_os("QUOTRA_TEST_SCRATCH_ROOT")
                .expect("test scratch root must be explicitly supplied"),
        );
        assert!(root.is_absolute());
        fs::create_dir_all(&root).unwrap();
        let path = root.join(format!("statusline-cli-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn home(&self) -> PathBuf {
        self.0.join("synthetic-home")
    }
    fn seed(&self) {
        fs::create_dir(self.home()).unwrap();
        fs::write(
            self.home().join(".credentials.json"),
            b"SYNTHETIC-CREDENTIAL-SECRET",
        )
        .unwrap();
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn command() -> Command {
    Command::new(env!("CARGO_BIN_EXE_quotra-statusline-cli"))
}
fn invoke(args: &[&str], data: &[u8]) -> Output {
    invoke_command(command().args(args), data)
}
fn invoke_command(command: &mut Command, data: &[u8]) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(data).unwrap();
    child.wait_with_output().unwrap()
}
fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}
fn payload(id: &str) -> Vec<u8> {
    json!({"session_id":id,"prompt":"SYNTHETIC-PROMPT-SECRET", "token":"SYNTHETIC-TOKEN-SECRET", "model":{"display_name":"Test model"},
      "rate_limits":{"five_hour":{"used_percentage":23.4,"resets_at":4102444800_i64,"secret":"SYNTHETIC-WINDOW-SECRET"},"seven_day":{"used_percentage":80,"resets_at":4102444801_i64}}}).to_string().into_bytes()
}
fn assert_no_secret(data: &[u8]) {
    assert!(!String::from_utf8_lossy(data).contains("SECRET"));
}

#[test]
fn stdio_collects_only_quota_and_displays() {
    let s = Scratch::new();
    s.seed();
    let home = s.home();
    let result = invoke(&["collect", "--home", path(&home)], &payload("session_1"));
    assert!(result.status.success());
    assert_eq!(result.stdout, b"Test model | 5h: 23.4% | 7d: 80%\n");
    assert!(result.stderr.is_empty());
    let raw = fs::read(home.join("quotra/statusline-usage.json")).unwrap();
    assert_no_secret(&raw);
    let sample: Value = serde_json::from_slice(&raw).unwrap();
    let keys: std::collections::BTreeSet<_> = sample
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "captured_at",
            "credential_fingerprint",
            "five_hour",
            "seven_day"
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(
        sample["five_hour"],
        json!({"used_percentage":23.4,"resets_at":4102444800_i64})
    );
    let binding = fs::read(home.join("quotra/session-session_1.txt")).unwrap();
    assert_no_secret(&binding);
    assert_eq!(binding.len(), 64);
    assert_no_secret(&result.stdout);
    assert_no_secret(&result.stderr);
    fs::write(
        home.join(".credentials.json"),
        b"SYNTHETIC-OTHER-CREDENTIAL-SECRET",
    )
    .unwrap();
    let result = invoke(&["collect", "--home", path(&home)], &payload("session_1"));
    assert!(result.status.success());
    assert_eq!(result.stdout, b"Test model | 5h: 23.4% | 7d: 80%\n");
    assert_eq!(result.stderr, b"statusline: collection unavailable\n");
    assert_eq!(
        fs::read(home.join("quotra/statusline-usage.json")).unwrap(),
        raw
    );
}

#[cfg(windows)]
#[test]
fn bundled_powershell_passes_stdin_and_empty_quota_does_not_replace_the_sample() {
    let scratch = Scratch::new();
    scratch.seed();
    let installed = scratch.0.join("Quotra programs");
    fs::create_dir(&installed).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_quotra-statusline-cli"), installed.join("quotra-statusline-cli.exe")).unwrap();
    let script = installed.join("claude-statusline.ps1");
    fs::write(&script, include_bytes!("../../../tools/release/claude-statusline.ps1")).unwrap();
    let powershell = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let run = |data: &[u8]| invoke_command(Command::new(&powershell)
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "RemoteSigned", "-File"])
        .arg(&script).env("CLAUDE_CONFIG_DIR", scratch.home()), data);
    let result = run(&payload("official-json"));
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert!(String::from_utf8_lossy(&result.stdout).contains("5h: 23.4% | 7d: 80%"));
    let sample = scratch.home().join("quotra/statusline-usage.json");
    let first = fs::read(&sample).unwrap();
    let result = run(br#"{"session_id":"before-first-response","context_window":{"used_percentage":8}}"#);
    assert!(result.status.success());
    assert_eq!(fs::read(sample).unwrap(), first);
    assert!(!scratch.home().join("settings.json").exists());
}

#[test]
fn input_errors_are_bounded_sanitized_and_do_not_write() {
    let s = Scratch::new();
    s.seed();
    let home = s.home();
    for data in [
        b"{ SYNTHETIC-SECRET".to_vec(),
        vec![0xff],
        vec![b' '; 1024 * 1024 + 1],
        b"".to_vec(),
    ] {
        let result = invoke(&["collect", "--home", path(&home)], &data);
        assert_eq!(result.status.code(), Some(3));
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, b"statusline: invalid input\n");
        assert!(!home.join("quotra").exists());
    }
    for id in ["../secret", "", "bad/path", "bad\\path"] {
        let result = invoke(&["collect", "--home", path(&home)], &payload(id));
        assert!(result.status.success());
        assert!(result.stdout.starts_with(b"Test model"));
        assert_eq!(result.stderr, b"statusline: collection unavailable\n");
        assert!(!home.join("quotra").exists());
    }
}

#[test]
fn hostile_display_is_one_bounded_terminal_line() {
    let v =
        json!({"model":{"display_name":format!("M\n\r\u{1b}[31m\u{202e}{}", "x".repeat(1000))}})
            .to_string();
    let result = invoke(&["display"], v.as_bytes());
    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert!(result.stdout.len() <= 513);
    assert_eq!(result.stdout.iter().filter(|&&b| b == b'\n').count(), 1);
    assert!(!result.stdout.contains(&0x1b));
    assert!(!result.stdout.contains(&b'\r'));
    assert!(!String::from_utf8_lossy(&result.stdout).contains('\u{202e}'));
}

#[test]
fn only_explicit_home_and_action_can_write() {
    let s = Scratch::new();
    s.seed();
    let home = s.home();
    let result = invoke(&["display"], &payload("session"));
    assert!(result.status.success());
    assert!(!home.join("quotra").exists());
    for args in [
        vec![],
        vec!["collect"],
        vec!["collect", "--home", "relative-secret"],
        vec!["install", "--home", path(&home)],
        vec!["collect", "--home", path(&home), "extra-secret"],
    ] {
        let result = invoke(&args, b"");
        assert_eq!(result.status.code(), Some(2));
        assert_no_secret(&result.stderr);
    }
    assert!(!home.join("settings.json").exists());
    assert!(!home.join("quotra").exists());
}

#[test]
fn collection_failure_does_not_hide_display() {
    let s = Scratch::new();
    fs::create_dir(s.home()).unwrap();
    let home = s.home();
    let result = invoke(&["collect", "--home", path(&home)], &payload("valid"));
    assert!(result.status.success());
    assert!(result.stdout.starts_with(b"Test model"));
    assert_eq!(result.stderr, b"statusline: collection unavailable\n");
    assert!(!home.join("quotra").exists());
}

#[test]
fn install_remove_keep_unrelated_configuration_and_reject_conflicts() {
    let s = Scratch::new();
    fs::create_dir(s.home()).unwrap();
    let home = s.home();
    let settings = home.join("settings.json");
    let nested = r#"[ 123456789012345678901234567890, { "z" : 0.1234567890123456789012345 } ]"#;
    fs::write(
        &settings,
        format!(r#"{{"unrelated":{nested},"statusLine":null}}"#),
    )
    .unwrap();
    let command = "caller-chosen-test-command";
    let installed = invoke(
        &["install", "--home", path(&home), "--command", command],
        b"",
    );
    #[cfg(not(windows))]
    {
        assert_eq!(installed.status.code(), Some(4));
        return;
    }
    #[cfg(windows)]
    {
        assert!(installed.status.success());
        assert!(fs::read_to_string(&settings).unwrap().contains(nested));
        let actual: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        assert_eq!(actual["statusLine"]["command"], command);
        let wrong_remove = invoke(
            &[
                "remove",
                "--home",
                path(&home),
                "--command",
                "different-command",
            ],
            b"",
        );
        assert!(wrong_remove.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&settings).unwrap()).unwrap(),
            actual
        );
        let installed_again = invoke(
            &["install", "--home", path(&home), "--command", command],
            b"",
        );
        assert!(installed_again.status.success());
        let removed = invoke(
            &["remove", "--home", path(&home), "--command", command],
            b"",
        );
        assert!(removed.status.success());
        let after = fs::read_to_string(&settings).unwrap();
        assert!(after.contains(nested));
        assert!(serde_json::from_str::<Value>(&after)
            .unwrap()
            .get("statusLine")
            .is_none());
        for original in [
            r#"{"statusLine":{"command":"unrelated"},"private":"SYNTHETIC-SECRET"}"#,
            r#"{"duplicate":1,"duplicate":2}"#,
            "{",
        ] {
            fs::write(&settings, original).unwrap();
            let result = invoke(
                &["install", "--home", path(&home), "--command", command],
                b"",
            );
            assert_eq!(result.status.code(), Some(4));
            assert_no_secret(&result.stderr);
            assert_eq!(fs::read_to_string(&settings).unwrap(), original);
        }
    }
}

#[test]
fn maximum_input_and_open_pipe_overflow_are_bounded() {
    let limit = 1024 * 1024;
    let mut valid = b"{}".to_vec();
    valid.resize(limit, b' ');
    let result = invoke(&["display"], &valid);
    assert!(result.status.success());
    assert_eq!(result.stdout, b"\n");
    let mut child = command()
        .arg("display")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&vec![b' '; limit + 1])
        .unwrap();
    let mut finished = false;
    for _ in 0..100 {
        if child.try_wait().unwrap().is_some() {
            finished = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    if !finished {
        child.kill().unwrap();
    }
    let result = child.wait_with_output().unwrap();
    assert!(finished, "oversized input waited for EOF");
    assert_eq!(result.status.code(), Some(3));
    assert!(result.stdout.is_empty());
    assert_eq!(result.stderr, b"statusline: invalid input\n");
}

#[test]
fn closed_output_pipe_is_a_clean_error() {
    let mut child = command()
        .arg("display")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&payload("session"))
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(5));
    assert!(result.stderr.is_empty());
}

#[test]
fn abrupt_termination_before_eof_has_no_effect() {
    let s = Scratch::new();
    s.seed();
    let home = s.home();
    let original = b"{\"unrelated\":\"preserve\"}";
    fs::write(home.join("settings.json"), original).unwrap();
    let mut child = command()
        .args(["collect", "--home", path(&home)])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&payload("will_be_killed"))
        .unwrap();
    thread::sleep(Duration::from_millis(150));
    assert!(child.try_wait().unwrap().is_none());
    child.kill().unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert_no_secret(&result.stderr);
    assert!(!home.join("quotra").exists());
    assert_eq!(fs::read(home.join("settings.json")).unwrap(), original);
}

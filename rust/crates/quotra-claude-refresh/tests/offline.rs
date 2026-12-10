use quotra_claude_refresh::{Error, PreparedRefresh, TOKEN_ENDPOINT};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

const ACCESS_A: &str = "synthetic-access-a";
const REFRESH_A: &str = "synthetic-refresh-a";
const ACCESS_B: &str = "synthetic-access-b";
const REFRESH_B: &str = "synthetic-refresh-b";
const NOW: i64 = 1_800_000_000_000;
static NEXT: AtomicU64 = AtomicU64::new(0);

// Test-only storage. All content is synthetic; no system profile discovery,
// environment credential settings, key stores, production network, or registry.
// No claim that this toy store offers production locks, ACLs or CAS.
struct Fixture {
    dir: PathBuf,
    path: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from(
            std::env::var_os("QUOTRA_TEST_SCRATCH")
                .expect("set QUOTRA_TEST_SCRATCH to an isolated scratch directory"),
        );
        assert!(root.is_absolute());
        let dir = root.join(format!(
            "quotra-refresh-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("synthetic.json");
        let fixture = Self { dir, path };
        fixture.write(&original());
        fixture
    }
    fn write(&self, value: &Value) {
        fs::write(&self.path, value.to_string()).unwrap();
    }
    fn read(&self) -> String {
        fs::read_to_string(&self.path).unwrap()
    }
    fn value(&self) -> Value {
        serde_json::from_str(&self.read()).unwrap()
    }
    fn replace(&self, contents: &str) {
        let temp = self.dir.join("synthetic.tmp");
        fs::write(&temp, contents).unwrap();
        fs::rename(temp, &self.path).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).unwrap();
    }
}
fn original() -> Value {
    json!({"root":"keep", "claudeAiOauth":{"accessToken":ACCESS_A,"refreshToken":REFRESH_A,
        "expiresAt":NOW-1000,"scopes":["old"],"subscriptionType":"max","future":{"keep":true}}})
}
fn response() -> String {
    json!({"access_token":ACCESS_B,"refresh_token":REFRESH_B,"expires_in":3600,
    "token_type":"Bearer", "scope":"user:inference user:profile"})
    .to_string()
}
fn prepare(f: &Fixture) -> PreparedRefresh {
    PreparedRefresh::prepare(&f.read()).unwrap()
}

// A fake transport that makes zero network connections. It checks the exact
// contract while deliberately receiving only synthetic secret material.
struct Fake {
    calls: usize,
}
enum Reply {
    Success(String),
    Http(u16),
    Timeout,
}
impl Fake {
    fn send(
        &mut self,
        endpoint: &str,
        method: &str,
        accept: &str,
        content_type: &str,
        body: &str,
        reply: Reply,
    ) -> Reply {
        self.calls += 1;
        assert_eq!(endpoint, "https://platform.claude.com/v1/oauth/token");
        assert_eq!(method, "POST");
        assert_eq!(accept, "application/json");
        assert_eq!(content_type, "application/json; charset=utf-8");
        let sent: Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            sent,
            json!({"grant_type":"refresh_token", "refresh_token":REFRESH_A,
            "client_id":"9d1c250a-e61b-44d9-88ed-5944d1962f5e"})
        );
        reply
    }
}
fn send(fake: &mut Fake, p: &PreparedRefresh, reply: Reply) -> Reply {
    let body = p.request_body();
    fake.send(
        TOKEN_ENDPOINT,
        "POST",
        "application/json",
        "application/json; charset=utf-8",
        body.expose(),
        reply,
    )
}

#[test]
fn success_rotates_and_preserves_fields_and_late_unrelated_changes() {
    let f = Fixture::new();
    let p = prepare(&f);
    let mut fake = Fake { calls: 0 };
    let Reply::Success(body) = send(&mut fake, &p, Reply::Success(response())) else {
        panic!()
    };
    let pending = p.stage(&body, NOW).unwrap();
    let mut latest = f.value();
    latest["root"] = json!("changed-by-settings-writer");
    latest["claudeAiOauth"]["another"] = json!("late");
    f.write(&latest);
    let merged = pending.merge_into(&f.read()).unwrap();
    f.replace(merged.expose());
    let actual = f.value();
    assert_eq!(actual["root"], "changed-by-settings-writer");
    assert_eq!(actual["claudeAiOauth"]["future"]["keep"], true);
    assert_eq!(actual["claudeAiOauth"]["another"], "late");
    assert_eq!(actual["claudeAiOauth"]["subscriptionType"], "max");
    assert_eq!(actual["claudeAiOauth"]["accessToken"], ACCESS_B);
    assert_eq!(actual["claudeAiOauth"]["refreshToken"], REFRESH_B);
    assert_eq!(actual["claudeAiOauth"]["expiresAt"], NOW + 3_600_000);
    assert_eq!(
        actual["claudeAiOauth"]["scopes"],
        json!(["user:inference", "user:profile"])
    );
    assert_eq!(fake.calls, 1);
}

#[test]
fn changed_account_is_not_overwritten_and_rotated_material_is_retainable() {
    let f = Fixture::new();
    let pending = prepare(&f).stage(&response(), NOW).unwrap();
    let mut changed = original();
    changed["claudeAiOauth"]["accessToken"] = json!("synthetic-other-account");
    f.write(&changed);
    assert_eq!(
        pending.merge_into(&f.read()).unwrap_err(),
        Error::AccountChanged
    );
    assert_eq!(f.value(), changed);
    let recovery = pending.recovery_json();
    let recovery_value: Value = serde_json::from_str(recovery.expose()).unwrap();
    assert_eq!(recovery_value["oauth"]["refreshToken"], REFRESH_B);
    assert_eq!(
        recovery_value["originalFingerprint"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
}

#[test]
fn concurrent_account_change_while_fake_request_is_in_flight() {
    use std::sync::mpsc;
    let f = Fixture::new();
    let prepared = prepare(&f);
    let (started_tx, started_rx) = mpsc::channel();
    let (changed_tx, changed_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let f_ref = &f;
        let request = scope.spawn(move || {
            let mut fake = Fake { calls: 0 };
            let reply = send(&mut fake, &prepared, Reply::Success(response()));
            // Simulate a response that remains in flight until the writer finishes.
            started_tx.send(()).unwrap();
            changed_rx.recv().unwrap();
            let Reply::Success(body) = reply else {
                panic!()
            };
            let pending = prepared.stage(&body, NOW).unwrap();
            assert_eq!(
                pending.merge_into(&f_ref.read()).unwrap_err(),
                Error::AccountChanged
            );
            assert_eq!(fake.calls, 1);
        });
        started_rx.recv().unwrap();
        let mut latest = original();
        latest["claudeAiOauth"]["accessToken"] = json!("synthetic-concurrent-account");
        f.write(&latest);
        changed_tx.send(()).unwrap();
        request.join().unwrap();
        assert_eq!(f.value(), latest);
    });
}

#[test]
fn refresh_or_expiry_change_also_rejects() {
    for key in ["refreshToken", "expiresAt"] {
        let f = Fixture::new();
        let pending = prepare(&f).stage(&response(), NOW).unwrap();
        let mut changed = f.value();
        changed["claudeAiOauth"][key] = if key == "expiresAt" {
            json!(NOW + 1)
        } else {
            json!("synthetic-other-refresh")
        };
        f.write(&changed);
        assert_eq!(
            pending.merge_into(&f.read()).unwrap_err(),
            Error::AccountChanged
        );
        assert_eq!(f.value(), changed);
    }
}

#[test]
fn absent_rotation_and_scope_preserve_existing_values() {
    let f = Fixture::new();
    for response in [
        json!({"access_token":ACCESS_B,"expires_in":1}),
        json!({"access_token":ACCESS_B,"refresh_token":null,"scope":null,"expires_in":1}),
    ] {
        let pending = prepare(&f).stage(&response.to_string(), NOW).unwrap();
        let actual: Value =
            serde_json::from_str(pending.merge_into(&f.read()).unwrap().expose()).unwrap();
        assert_eq!(actual["claudeAiOauth"]["refreshToken"], REFRESH_A);
        assert_eq!(actual["claudeAiOauth"]["scopes"], json!(["old"]));
        assert_eq!(actual["claudeAiOauth"]["expiresAt"], NOW + 1000);
    }
}

#[test]
fn injected_error_and_timeout_do_not_touch_files_or_retry() {
    for reply in [Reply::Http(401), Reply::Timeout] {
        let f = Fixture::new();
        let before = f.read();
        let p = prepare(&f);
        let mut fake = Fake { calls: 0 };
        match send(&mut fake, &p, reply) {
            Reply::Http(status) => assert_eq!(status, 401),
            Reply::Timeout => (), // The server might have rotated before the timeout.
            Reply::Success(_) => panic!(),
        }
        assert_eq!(fake.calls, 1);
        assert_eq!(f.read(), before);
    }
}

#[test]
fn invalid_success_bodies_do_not_update_file_and_errors_are_redacted() {
    let f = Fixture::new();
    let before = f.read();
    for body in [
        format!("{{\"access_token\":\"{ACCESS_B}\"}}"),
        json!({"access_token":ACCESS_B,"refresh_token":REFRESH_B,"expires_in":0}).to_string(),
        json!({"access_token":ACCESS_B,"refresh_token":REFRESH_B,"expires_in":31_536_001}).to_string(),
        json!({"access_token":ACCESS_B,"refresh_token":REFRESH_B,"expires_in":100,"token_type":"Basic"}).to_string(),
        format!("invalid {REFRESH_B}"),
    ] {
        let err = prepare(&f).stage(&body, NOW).unwrap_err();
        assert_eq!(err, Error::InvalidResponse);
        assert!(!format!("{err:?} {err}").contains(REFRESH_B));
        assert_eq!(f.read(), before);
    }
}

#[test]
fn secrets_and_untrusted_fields_are_not_in_debug() {
    let mut v = original();
    v["claudeAiOauth"]["subscriptionType"] = json!("synthetic-sensitive-plan");
    let p = PreparedRefresh::prepare(&v.to_string()).unwrap();
    let request = p.request_body();
    let request_debug = format!("{p:?} {request:?}");
    let pending = p.stage(&response(), NOW).unwrap();
    let merged = pending.merge_into(&v.to_string()).unwrap();
    let text = format!(
        "{request_debug} {pending:?} {merged:?} {:?}",
        pending.recovery_json()
    );
    for secret in [
        ACCESS_A,
        ACCESS_B,
        REFRESH_A,
        REFRESH_B,
        "synthetic-sensitive-plan",
    ] {
        assert!(!text.contains(secret));
    }
}

#[test]
fn bounded_inputs_bom_and_missing_refresh() {
    let oversized = "x".repeat(quotra_claude_refresh::MAX_JSON_BYTES + 1);
    assert_eq!(
        PreparedRefresh::prepare(&oversized).unwrap_err(),
        Error::InputTooLarge
    );
    assert!(PreparedRefresh::prepare(&format!("\u{feff}{}", original())).is_ok());
    let mut missing = original();
    missing["claudeAiOauth"]
        .as_object_mut()
        .unwrap()
        .remove("refreshToken");
    assert_eq!(
        PreparedRefresh::prepare(&missing.to_string()).unwrap_err(),
        Error::MissingRefreshToken
    );
    let p = PreparedRefresh::prepare(&original().to_string()).unwrap();
    assert_eq!(p.stage(&oversized, NOW).unwrap_err(), Error::InputTooLarge);
}

#[test]
fn pure_recovery_checks_fingerprint_and_validates_journal() {
    let f = Fixture::new();
    let pending = prepare(&f).stage(&response(), NOW).unwrap();
    let record = pending.recovery_json();
    let mut latest = original();
    latest["root"] = json!("new-unrelated-setting");
    let recovered =
        quotra_claude_refresh::recover_pending(&latest.to_string(), record.expose()).unwrap();
    let value: Value = serde_json::from_str(recovered.expose()).unwrap();
    assert_eq!(value["root"], "new-unrelated-setting");
    assert_eq!(value["claudeAiOauth"]["refreshToken"], REFRESH_B);
    latest["claudeAiOauth"]["accessToken"] = json!("synthetic-new-account");
    assert_eq!(
        quotra_claude_refresh::recover_pending(&latest.to_string(), record.expose()).unwrap_err(),
        Error::AccountChanged
    );
    for invalid in [json!(null), json!(3), json!(""), json!(["ok", 4])] {
        let mut corrupt: Value = serde_json::from_str(record.expose()).unwrap();
        corrupt["oauth"]["scopes"] = invalid;
        assert_eq!(
            quotra_claude_refresh::recover_pending(&original().to_string(), &corrupt.to_string())
                .unwrap_err(),
            Error::InvalidResponse
        );
    }
    assert_eq!(f.read(), original().to_string());
}

#[test]
fn check_then_replace_is_not_a_compare_and_swap() {
    // Synthetic demonstration of the explicitly documented non-cooperating-writer
    // race. No production adapter may treat merge_into() as a file-level CAS.
    let f = Fixture::new();
    let pending = prepare(&f).stage(&response(), NOW).unwrap();
    let checked = pending.merge_into(&f.read()).unwrap();
    let mut other = original();
    other["claudeAiOauth"]["accessToken"] = json!("synthetic-late-account");
    f.write(&other);
    f.replace(checked.expose());
    assert_ne!(f.value(), other); // This is why no real file writer is provided.
}

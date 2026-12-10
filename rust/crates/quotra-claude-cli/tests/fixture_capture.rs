use chrono::{DateTime, Utc};
use quotra_claude_cli::{
    bind_observation,
    fixture_capture::{
        AuthStream, CaptureError, FixtureAuthCapture, FixtureFailure, FixtureScreenCapture,
    },
    AuthError, MAX_AUTH_BYTES, MAX_CAPTURE_BYTES,
};

const AUTH: &str = r#"{"loggedIn":true,"authMethod":"oauth_token","subscriptionType":"max","accountUuid":"36f82fa9-f16d-4d48-99f4-678a6136c09b","email":"person@example.test"}"#;
const SCREEN: &str = "Synthetic ✓\nCurrent session\n17% used\nCurrent week (all models)\n42% used";
fn at() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-15T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}
fn completed_auth(out: &[u8], err: &[u8], exit: i32) -> FixtureAuthCapture {
    let mut a = FixtureAuthCapture::new();
    // An exit can race ahead of the draining of inherited pipes.
    a.exit(exit).unwrap();
    a.push(AuthStream::Stdout, out).unwrap();
    a.push(AuthStream::Stderr, err).unwrap();
    a.eof(AuthStream::Stderr).unwrap();
    a.eof(AuthStream::Stdout).unwrap();
    a
}
fn finish_auth(a: FixtureAuthCapture) -> Result<quotra_claude_cli::AuthStatus, CaptureError> {
    a.finish(|_| false)
}

#[test]
fn fragmented_synthetic_pipeline_binds_and_redacts() {
    // Every possible UTF-8 byte split, including the middle of the checkmark.
    for split in 0..=SCREEN.len() {
        let mut screen = FixtureScreenCapture::new();
        screen.push(&SCREEN.as_bytes()[..split]).unwrap();
        screen.push(&SCREEN.as_bytes()[split..]).unwrap();
        assert_eq!(format!("{screen:?}"), "FixtureScreenCapture([redacted])");
        screen.close().unwrap();
        let usage = screen.finish(at()).unwrap();
        let mut before = FixtureAuthCapture::new();
        for chunk in AUTH.as_bytes().chunks(3) {
            before.push(AuthStream::Stdout, chunk).unwrap();
        }
        before.eof(AuthStream::Stdout).unwrap();
        before.eof(AuthStream::Stderr).unwrap();
        before.exit(0).unwrap();
        assert_eq!(format!("{before:?}"), "FixtureAuthCapture([redacted])");
        let a = finish_auth(before).unwrap();
        let b = finish_auth(completed_auth(AUTH.as_bytes(), b"diagnostic", 0)).unwrap();
        let bound = bind_observation(&a, &b, usage).unwrap();
        assert_eq!((bound.session.used, bound.weekly.used), (0.17, 0.42));
    }
}

#[test]
fn auth_requires_both_eofs_and_exit() {
    for omissions in 1..8 {
        let mut a = FixtureAuthCapture::new();
        a.push(AuthStream::Stdout, AUTH.as_bytes()).unwrap();
        if omissions & 1 == 0 {
            a.eof(AuthStream::Stdout).unwrap();
        }
        if omissions & 2 == 0 {
            a.eof(AuthStream::Stderr).unwrap();
        }
        if omissions & 4 == 0 {
            a.exit(0).unwrap();
        }
        assert_eq!(finish_auth(a), Err(CaptureError::Incomplete));
    }
    assert!(finish_auth(completed_auth(AUTH.as_bytes(), b"", 0)).is_ok());
    assert_eq!(
        finish_auth(completed_auth(AUTH.as_bytes(), b"", 1)),
        Err(CaptureError::Auth(AuthError::InconsistentExit))
    );
    assert!(
        !finish_auth(completed_auth(br#"{"loggedIn":false}"#, b"", 1))
            .unwrap()
            .logged_in()
    );
}

#[test]
fn auth_joint_budget_utf8_and_malformed_are_fail_closed() {
    // Exactly the joint limit succeeds; one extra byte on either stream poisons it.
    let mut a = FixtureAuthCapture::new();
    let json = br#"{"loggedIn":false}"#;
    a.push(AuthStream::Stdout, json).unwrap();
    a.push(AuthStream::Stderr, &vec![b'x'; MAX_AUTH_BYTES - json.len()])
        .unwrap();
    a.eof(AuthStream::Stdout).unwrap();
    a.eof(AuthStream::Stderr).unwrap();
    a.exit(0).unwrap();
    assert!(finish_auth(a).is_ok());
    for overflow in [AuthStream::Stdout, AuthStream::Stderr] {
        let mut a = FixtureAuthCapture::new();
        a.push(AuthStream::Stdout, json).unwrap();
        a.push(AuthStream::Stderr, &vec![b'x'; MAX_AUTH_BYTES - json.len()])
            .unwrap();
        assert_eq!(a.push(overflow, b"x"), Err(CaptureError::TooLarge));
        assert_eq!(a.eof(AuthStream::Stdout), Err(CaptureError::TooLarge));
        assert_eq!(finish_auth(a), Err(CaptureError::TooLarge));
    }
    for (stdout, stderr) in [
        (b"\xff".as_slice(), b"".as_slice()),
        (json.as_slice(), b"\xe2\x82".as_slice()),
    ] {
        assert_eq!(
            finish_auth(completed_auth(stdout, stderr, 0)),
            Err(CaptureError::InvalidUtf8)
        );
    }
    assert_eq!(
        finish_auth(completed_auth(br#"{"loggedIn":true"#, b"", 0)),
        Err(CaptureError::Auth(AuthError::Malformed))
    );
    assert_eq!(
        finish_auth(completed_auth(
            br#"{"loggedIn":true,"accountUuid":"no"}"#,
            b"",
            0
        )),
        Err(CaptureError::Auth(AuthError::InvalidIdentity))
    );
}

#[test]
fn injected_failure_and_invalid_sequence_poison_auth() {
    for (failure, expected) in [
        (FixtureFailure::Cancelled, CaptureError::Cancelled),
        (FixtureFailure::TimedOut, CaptureError::TimedOut),
        (FixtureFailure::ReadFailed, CaptureError::ReadFailed),
    ] {
        let mut a = completed_auth(AUTH.as_bytes(), b"", 0);
        assert_eq!(a.fail(failure), expected);
        assert_eq!(a.fail(FixtureFailure::ReadFailed), expected);
        assert_eq!(finish_auth(a), Err(expected));
    }
    for mode in 0..3 {
        let mut a = FixtureAuthCapture::new();
        a.eof(AuthStream::Stdout).unwrap();
        let res = match mode {
            0 => a.push(AuthStream::Stdout, b"x"),
            1 => a.eof(AuthStream::Stdout),
            _ => {
                a.exit(0).unwrap();
                a.exit(0)
            }
        };
        assert_eq!(res, Err(CaptureError::Protocol));
        assert_eq!(finish_auth(a), Err(CaptureError::Protocol));
    }
}

#[test]
fn screen_limits_truncation_dialogs_and_failure_events() {
    let mut no_close = FixtureScreenCapture::new();
    no_close.push(SCREEN.as_bytes()).unwrap();
    assert_eq!(no_close.finish(at()), Err(CaptureError::Incomplete));
    for bytes in [
        b"Current session\n17% used\nCurrent week (all models)\n".as_slice(),
        b"Current session\n17% used\nCurrent week (all models)\n42% used\x1b[31".as_slice(),
        b"Current session\n17% used\nCurrent week (all models)\n42% used\x1b]8;;x".as_slice(),
        b"Current session\n17% used\nCurrent week (all models)\n42% used\n99% used".as_slice(),
    ] {
        let mut s = FixtureScreenCapture::new();
        s.push(bytes).unwrap();
        s.close().unwrap();
        assert_eq!(s.finish(at()), Err(CaptureError::InvalidScreen));
    }
    let mut s = FixtureScreenCapture::new();
    s.push(format!("{SCREEN}\nDo you trust this folder?").as_bytes())
        .unwrap();
    s.close().unwrap();
    assert_eq!(s.finish(at()), Err(CaptureError::Dialog));
    let mut s = FixtureScreenCapture::new();
    s.push(b"\xf0\x9f").unwrap();
    s.close().unwrap();
    assert_eq!(s.finish(at()), Err(CaptureError::InvalidUtf8));
    let mut s = FixtureScreenCapture::new();
    s.push(SCREEN.as_bytes()).unwrap();
    s.push(&vec![b' '; MAX_CAPTURE_BYTES - SCREEN.len()])
        .unwrap();
    s.close().unwrap();
    assert!(s.finish(at()).is_ok());
    let mut s = FixtureScreenCapture::new();
    s.push(&vec![b'x'; MAX_CAPTURE_BYTES]).unwrap();
    assert_eq!(s.push(b"x"), Err(CaptureError::TooLarge));
    assert_eq!(s.finish(at()), Err(CaptureError::TooLarge));
    for (failure, expected) in [
        (FixtureFailure::Cancelled, CaptureError::Cancelled),
        (FixtureFailure::TimedOut, CaptureError::TimedOut),
        (FixtureFailure::ReadFailed, CaptureError::ReadFailed),
    ] {
        let mut s = FixtureScreenCapture::new();
        s.push(SCREEN.as_bytes()).unwrap();
        s.close().unwrap();
        assert_eq!(s.fail(failure), expected);
        assert_eq!(s.finish(at()), Err(expected));
    }
    let mut s = FixtureScreenCapture::new();
    s.close().unwrap();
    assert_eq!(s.push(b"x"), Err(CaptureError::Protocol));
    assert_eq!(s.finish(at()), Err(CaptureError::Protocol));
}

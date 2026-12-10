use chrono::{DateTime, Utc};
use quotra_claude_cli::*;

const ACCOUNT: &str = "36f82fa9-f16d-4d48-99f4-678a6136c09b";
const ORG: &str = "687f9a57-87df-4f63-92d3-0044c1ab56db";
const OTHER: &str = "7ab99018-404e-4723-b746-bf1d58ca5a6b";
fn at() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-15T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}
fn auth(s: &str) -> Result<AuthStatus, AuthError> {
    parse_auth_status(s, 0, |p| p.eq_ignore_ascii_case("C:\\synthetic\\home"))
}
fn valid(account: &str, org: &str, email: &str) -> String {
    format!(
        r#"{{"loggedIn":true,"authMethod":"oauth_token","subscriptionType":"Max","apiProvider":"firstParty","configDirectory":"C:\\synthetic\\home","accountUuid":"{account}","organizationUuid":"{org}","email":"{email}"}}"#
    )
}
fn screen(session: &str, weekly: &str) -> String {
    format!("Current session\n{session}\nCurrent week (all models)\n{weekly}")
}

#[test]
fn subscription_auth_identity_and_redaction() {
    let a = auth(&valid(ACCOUNT, ORG, "person@example.test")).unwrap();
    assert!(a.is_subscription_login() && a.has_stable_identity());
    assert_eq!(a.subscription(), Some("max"));
    assert_eq!(a.account().unwrap().to_string(), ACCOUNT);
    assert!(!format!("{a:?}").contains("example.test"));
    let b = auth(&valid(ACCOUNT, ORG, "PERSON@example.test")).unwrap();
    assert!(same_stable_identity(&a, &b));
    let changed = auth(&valid(OTHER, ORG, "person@example.test")).unwrap();
    assert!(!same_stable_identity(&a, &changed));
    let org_email = auth(&format!(r#"{{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"pro","organizationUuid":"{ORG}","email":"person@example.test"}}"#)).unwrap();
    assert!(org_email.has_stable_identity());
    let no_org = auth(r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"pro","email":"person@example.test"}"#).unwrap();
    assert!(!no_org.has_stable_identity());
    assert!(!same_stable_identity(&a, &no_org));
    assert_eq!(
        bind_observation(
            &a,
            &changed,
            parse_usage_capture(&screen("12% used", "34% used"), at()).unwrap()
        ),
        Err(BindError::IdentityChanged)
    );
    assert!(bind_observation(
        &a,
        &b,
        parse_usage_capture(&screen("12% used", "34% used"), at()).unwrap()
    )
    .is_ok());
}

#[test]
fn auth_failure_boundaries_and_exit_consistency() {
    assert!(
        !parse_auth_status(r#"{"loggedIn":false,"accountUuid":55}"#, 1, |_| panic!(
            "not called"
        ))
        .unwrap()
        .is_subscription_login()
    );
    for s in [
        r#"{}"#,
        r#"[]"#,
        r#"{"loggedIn":null}"#,
        r#"{"loggedIn":1}"#,
    ] {
        assert_eq!(auth(s), Err(AuthError::Incomplete));
    }
    assert_eq!(auth("{malformed"), Err(AuthError::Malformed));
    assert_eq!(
        auth(&" ".repeat(MAX_AUTH_BYTES + 1)),
        Err(AuthError::TooLarge)
    );
    assert_eq!(
        auth(r#"{"loggedIn":true,"authMethod":5}"#),
        Err(AuthError::InvalidField)
    );
    assert_eq!(
        auth(r#"{"loggedIn":true,"accountUuid":"bogus"}"#),
        Err(AuthError::InvalidIdentity)
    );
    assert_eq!(
        auth(&format!(
            r#"{{"loggedIn":true,"accountUuid":"{ACCOUNT}","user_uuid":"{OTHER}"}}"#
        )),
        Err(AuthError::ConflictingIdentity)
    );
    assert_eq!(
        auth(&format!(
            r#"{{"loggedIn":true,"accountUuid":"{ACCOUNT}","user_uuid":"{ACCOUNT}"}}"#
        ))
        .unwrap()
        .account(),
        None
    ); // ineligible login strips identity
    assert_eq!(
        auth(r#"{"loggedIn":true,"email":"not-an-email"}"#),
        Err(AuthError::InvalidIdentity)
    );
    assert_eq!(
        auth(r#"{"loggedIn":true,"email":"bad\n@x"}"#),
        Err(AuthError::InvalidIdentity)
    );
    assert_eq!(
        auth(r#"{"loggedIn":true,"configDirectory":"C:\\other"}"#),
        Err(AuthError::DifferentConfig)
    );
    assert_eq!(
        parse_auth_status(&valid(ACCOUNT, ORG, "x@example.test"), 1, |_| true),
        Err(AuthError::InconsistentExit)
    );
    assert!(!auth(&format!(r#"{{"loggedIn":true,"authMethod":"api_key","subscriptionType":"max","accountUuid":"{ACCOUNT}"}}"#)).unwrap().is_subscription_login());
    assert!(!auth(r#"{"loggedIn":true,"authMethod":"oauth_token","subscriptionType":"max","apiProvider":"bedrock"}"#).unwrap().is_subscription_login());
    let nested = format!(
        "{{\"loggedIn\":false,\"ignored\":{}0{}}}",
        "[".repeat(16),
        "]".repeat(16)
    );
    assert_eq!(auth(&nested), Err(AuthError::Malformed));
}

#[test]
fn guid_shapes_aliases_and_unbound_capture() {
    for value in [
        ACCOUNT.to_owned(),
        ACCOUNT.replace('-', ""),
        format!("{{{ACCOUNT}}}"),
        format!("({ACCOUNT})"),
    ] {
        let json = format!(
            r#"{{"loggedIn":true,"authMethod":"oauth_token","subscriptionType":"pro","user_uuid":"{value}"}}"#
        );
        assert_eq!(auth(&json).unwrap().account().unwrap().to_string(), ACCOUNT);
    }
    for value in [
        format!("urn:uuid:{ACCOUNT}"),
        format!("{{{}}}", ACCOUNT.replace('-', "")),
        "not-a-uuid".into(),
    ] {
        let json = format!(r#"{{"loggedIn":true,"accountUuid":"{value}"}}"#);
        assert_eq!(auth(&json), Err(AuthError::InvalidIdentity));
    }
    let unbound =
        auth(r#"{"loggedIn":true,"authMethod":"oauth_token","subscriptionType":"pro"}"#).unwrap();
    let usage = parse_usage_capture(&screen("12% used", "34% used"), at()).unwrap();
    assert_eq!(
        bind_observation(&unbound, &unbound, usage),
        Err(BindError::UnboundBefore)
    );
    let exact_limit = format!("{{\"loggedIn\":false}}{}", " ".repeat(MAX_AUTH_BYTES - 18));
    assert_eq!(exact_limit.len(), MAX_AUTH_BYTES);
    assert!(auth(&exact_limit).is_ok());
}

#[test]
fn usage_windows_resets_and_boundaries() {
    let capture = "Claude Code · Max\nCurrent session\n17% used\nResets 2026-10-15T18:00:00Z\nCurrent week (all models)\n42% used\nResets 2026-10-19T02:00:00+02:00\nExtra usage\n99% used\nCurrent week (Sonnet only)\n88% used";
    let parsed = parse_usage_capture(capture, at()).unwrap();
    assert_eq!((parsed.session.used, parsed.weekly.used), (0.17, 0.42));
    assert_eq!(
        parsed.weekly.resets_at.unwrap().to_rfc3339(),
        "2026-10-19T00:00:00+00:00"
    );
    assert_eq!(
        parsed.session.resets_at.unwrap().to_rfc3339(),
        "2026-10-15T18:00:00+00:00"
    );
    assert_eq!(parsed.captured_at, at());
    let inverse = parse_usage_capture(&screen("80% remaining", "25% remaining"), at()).unwrap();
    assert_eq!((inverse.session.used, inverse.weekly.used), (0.20, 0.75));
    let unknown = parse_usage_capture(
        &screen(
            "12% used\nResets next week",
            "34% used\n2026-10-15T12:00Z 2026-10-16T12:00Z",
        ),
        at(),
    )
    .unwrap();
    assert!(unknown.session.resets_at.is_none() && unknown.weekly.resets_at.is_none());
    let same_instant = parse_usage_capture(
        &screen(
            "12% used",
            "34% used\n2026-10-15T12:00Z 2026-10-15T14:00+02:00",
        ),
        at(),
    )
    .unwrap();
    assert_eq!(same_instant.weekly.resets_at, Some(at()));
}

#[test]
fn malformed_or_hostile_usage_fails_closed() {
    let cases = [
        "Current session\n12% used\nCurrent week (all models)\n",
        "Current session\n12% used\nCurrent session\n15% used\nCurrent week (all models)\n20% used",
        "Current session\n12% used\n20% remaining\nCurrent week (all models)\n20% used",
        "Current week (all models)\n20% used\nCurrent session\n12% used",
        "Current session\n12% used\nCurrent week (Sonnet only)\n88% used",
        "Current session\n12% used\nCurrent week (all models)\n40% used\x1b[31",
        "Current session\n12% used\nCurrent week (all models)\n40% used\x1b]8;;unfinished",
        "Current session\n12% used\nCurrent week (all models)\n42% used\n\x1b]8;;https://evil.invalid\x07Injected 99% used",
        "Current session\n12% used\nCurrent week (all models)\n42% used\x1b]8;;incomplete\x1bx",
    ];
    for case in cases {
        assert!(
            parse_usage_capture(case, at()).is_none(),
            "unexpected accept: {case:?}"
        );
    }
    for p in [
        "101% used",
        "-1% used",
        "+1% used",
        "12% used of 50%",
        "???% used",
        "1.234% used",
        "1000% used",
        "40%",
        "NaN% used",
        "12% used 13% used",
    ] {
        assert!(
            parse_usage_capture(&screen(p, "20% used"), at()).is_none(),
            "unexpected accept: {p}"
        );
    }
    let ansi = "\x1b[32mCurrent session\x1b[0m\r\n\x1b[1m12% used\x1b[0m\r\nCurrent week (all models)\n42% used";
    assert_eq!(parse_usage_capture(ansi, at()).unwrap().weekly.used, 0.42);
    assert!(parse_usage_capture(
        &format!(
            "{}{}",
            screen("12% used", "34% used"),
            " ".repeat(MAX_CAPTURE_BYTES)
        ),
        at()
    )
    .is_none());
    // A percentage after the 18-line section window is not accepted.
    assert!(parse_usage_capture(
        &screen(&format!("{}12% used", "\n".repeat(18)), "34% used"),
        at()
    )
    .is_none());
}

#[test]
fn prompt_and_dialog_are_distinct_guards() {
    assert!(is_ready_prompt(
        "Welcome\n❯\n──────────────────────\n? for shortcuts\n",
        1
    ));
    assert!(!is_ready_prompt("Welcome\n❯ Yes\n? for shortcuts\n", 1));
    assert!(!is_ready_prompt(
        "Welcome\n❯\nDo you trust this folder?\n",
        1
    ));
    assert!(!is_ready_prompt("Welcome\n❯\n", 1));
    assert!(!is_ready_prompt("❯\n? for shortcuts", usize::MAX));
    assert!(contains_unattended_dialog(
        "PLEASE DO YOU TRUST this folder?"
    ));
    assert!(contains_unattended_dialog(
        &"x".repeat(MAX_CAPTURE_BYTES + 1)
    ));
    assert!(!contains_unattended_dialog("Welcome\n❯\n? for shortcuts"));
}

#[test]
fn selection_exhaustive_truth_table() {
    for oauth in [
        OAuthOutcome::Success,
        OAuthOutcome::Recoverable,
        OAuthOutcome::Fatal,
    ] {
        for bits in 0..64 {
            let x = SelectionInput {
                cancelled: bits & 1 != 0,
                oauth,
                statusline_valid: bits & 2 != 0,
                had_credential: bits & 4 != 0,
                rate_limited: bits & 8 != 0,
                cli_opt_in: bits & 16 != 0,
                cli_cooldown: bits & 32 != 0,
            };
            let expected = if x.cancelled {
                Decision::Cancelled
            } else if oauth == OAuthOutcome::Success {
                Decision::OAuth
            } else if oauth == OAuthOutcome::Fatal {
                Decision::Fatal
            } else if x.had_credential && x.statusline_valid {
                Decision::Statusline
            } else if x.rate_limited {
                Decision::RateLimited
            } else if x.cli_opt_in && !x.cli_cooldown {
                Decision::TryCli
            } else {
                Decision::NoCli
            };
            assert_eq!(select(x), expected, "{x:?}");
        }
    }
}

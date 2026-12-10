use chrono::{TimeZone, Utc};
use quotra_claude::{cli, identity, oauth, statusline, usage, Error};
use serde_json::{json, Value};
use std::{path::Path, sync::atomic::{AtomicUsize, Ordering}};

const NOW: i64 = 1_800_000_000;
const ACCOUNT: &str = "11111111-1111-4111-8111-111111111111";
const ORG: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
fn root(expires: Option<i64>) -> Value {
    let mut root = json!({"rootMarker":"keep", "claudeAiOauth":{"accessToken":"fake-access-a", "refreshToken":"fake-refresh-a", "subscriptionType":"max", "scopes":["user:inference","user:profile"], "futureField":{"marker":"keep"}}});
    if let Some(expires) = expires { root["claudeAiOauth"]["expiresAt"] = json!(expires); }
    root
}
fn credential() -> oauth::Credential { oauth::parse_credential_value(&root(Some((NOW+3600)*1000))).unwrap() }
fn now() -> chrono::DateTime<Utc> { Utc.timestamp_opt(NOW,0).unwrap() }

#[test]
fn credential_parsing_and_redaction() {
    let c = credential();
    assert_eq!(c.access_token(), "fake-access-a"); assert_eq!(c.refresh_token(), Some("fake-refresh-a"));
    assert_eq!(c.plan.as_deref(), Some("max")); assert!(c.has_usage_scope);
    let debug = format!("{c:?}"); assert!(!debug.contains("fake-access-a") && !debug.contains("fake-refresh-a"));
    assert!(!c.needs_refresh(NOW*1000, None));
    assert!(c.needs_refresh((NOW+3540)*1000, None));
    assert!(c.needs_refresh(NOW*1000, Some("fake-access-a")));
    assert!(!c.needs_refresh(NOW*1000, Some("fake-access-b")));
    assert_eq!(c.check((NOW+3540)*1000,None,false),Err(Error::RefreshDisabled));
}
#[test]
fn credential_missing_invalid_and_scope() {
    assert_eq!(oauth::parse_credential("{}").unwrap_err(), Error::NotConnected);
    for token in ["bad token", "bad\n", "비밀"] { let mut r = root(None); r["claudeAiOauth"]["accessToken"] = json!(token); assert!(oauth::parse_credential_value(&r).is_err()); }
    for expiry in [json!(0), json!(-1), json!("123"), json!(253402300800000_i64)] { let mut r = root(None); r["claudeAiOauth"]["expiresAt"] = expiry; assert_eq!(oauth::parse_credential_value(&r).unwrap_err(), Error::InvalidCredential); }
    let mut r = root(None); r["claudeAiOauth"]["scopes"] = json!(["user:inference"]);
    assert!(!oauth::parse_credential_value(&r).unwrap().has_usage_scope);
    r["claudeAiOauth"]["scopes"] = json!(null); assert!(oauth::parse_credential_value(&r).unwrap().has_usage_scope);
}
#[test]
fn refresh_merge_rotates_and_preserves_unrelated_data() {
    let old = root(Some((NOW+20)*1000)); let c = oauth::parse_credential_value(&old).unwrap();
    let body = r#"{"access_token":"fake-access-b","refresh_token":"fake-refresh-b","expires_in":3600,"scope":"user:inference user:profile","token_type":"bearer"}"#;
    let updated = oauth::merge_refresh(&c, &old, body, NOW*1000).unwrap();
    assert_eq!(updated["rootMarker"], "keep"); assert_eq!(updated["claudeAiOauth"]["futureField"]["marker"], "keep");
    assert_eq!(updated["claudeAiOauth"]["accessToken"], "fake-access-b"); assert_eq!(updated["claudeAiOauth"]["refreshToken"], "fake-refresh-b");
    assert_eq!(updated["claudeAiOauth"]["expiresAt"], (NOW+3600)*1000);
    assert_eq!(updated["claudeAiOauth"]["scopes"], json!(["user:inference","user:profile"]));
    let payload = oauth::refresh_request_body(&c).unwrap(); assert_eq!(payload["client_id"],oauth::CLIENT_ID); assert_eq!(payload["refresh_token"],"fake-refresh-a");
    assert!(payload.get("access_token").is_none());
}
#[test]
fn refresh_optional_fields_keep_concurrent_values() {
    let old = root(None); let c = oauth::parse_credential_value(&old).unwrap();
    let mut latest = old.clone(); latest["claudeAiOauth"]["scopes"] = json!(["user:profile","user:concurrent"]);
    let updated = oauth::merge_refresh(&c,&latest,r#"{"access_token":"fake-access-b","expires_in":3600}"#,NOW*1000).unwrap();
    assert_eq!(updated["claudeAiOauth"]["refreshToken"], "fake-refresh-a"); assert_eq!(updated["claudeAiOauth"]["scopes"], json!(["user:profile","user:concurrent"]));
}
#[test]
fn refresh_rejects_bad_responses_and_account_changes() {
    let old = root(None); let c = oauth::parse_credential_value(&old).unwrap();
    for response in [r#"{}"#,r#"{"access_token":"","expires_in":3600}"#,r#"{"access_token":"ok","expires_in":0}"#,r#"{"access_token":"ok","expires_in":31536001}"#,r#"{"access_token":"ok","expires_in":3600,"token_type":"Basic"}"#,r#"{"access_token":"ok","expires_in":3600,"refresh_token":"bad token"}"#] {
        assert!(oauth::merge_refresh(&c,&old,response,NOW*1000).is_err(), "{response}");
    }
    let mut changed=old.clone(); changed["claudeAiOauth"]["accessToken"]=json!("fake-access-b");
    assert_eq!(oauth::merge_refresh(&c,&changed,r#"{"access_token":"ok","expires_in":3600}"#,NOW*1000),Err(Error::AccountChanged));
}
#[test]
fn refresh_failure_cooldown_is_fingerprint_scoped_and_redacted() {
    let c=credential(); let mut failures=oauth::RefreshFailures::default();
    let error=failures.record("C:/TEST", &c, 400, r#"{"error":"invalid_grant","error_description":"fake-refresh-a private"}"#, NOW,None);
    assert_eq!(error, Error::NotConnected); assert!(!error.to_string().contains("fake-refresh-a"));
    assert_eq!(failures.check("c:/test",&c,NOW+99999),Some(Error::NotConnected));
    let mut changed=root(None); changed["claudeAiOauth"]["accessToken"]=json!("fake-access-b");
    assert_eq!(failures.check("c:/test",&oauth::parse_credential_value(&changed).unwrap(),NOW),None);
    failures.record("x",&c,429,"{}",NOW,Some("1"));
    assert_eq!(failures.check("x",&c,NOW+59),Some(Error::RateLimited {retry_at:NOW+60}));
    assert_eq!(failures.check("x",&c,NOW+60),None);
}
#[test]
fn usage_windows_and_plan() {
    let s=usage::parse_usage(r#"{"seven_day":{"utilization":42},"five_hour":{"utilization":12}}"#,usage::plan_label(Some("MAX"))).unwrap();
    assert_eq!(s.primary.used,0.42); assert_eq!(s.secondary.unwrap().used,0.12); assert_eq!(s.plan.as_deref(),Some("Claude Max"));
    let s=usage::parse_usage(r#"{"five_hour":{"utilization":25}}"#,None).unwrap(); assert_eq!(s.primary.used,0.25); assert_eq!(s.primary_label,"5시간"); assert_eq!(s.history_key,"claude-five-hour");
    assert_eq!(usage::parse_usage(r#"{"seven_day":{"utilization":150}}"#,None).unwrap().primary.used,1.0);
}
#[test]
fn usage_schema_rejected_and_resets_optional() {
    for input in ["{}", "[]", r#"{"five_hour":{"utilization":-1}}"#, r#"{"five_hour":{"utilization":"12"}}"#, r#"{"five_hour":{}}"#] { assert!(usage::parse_usage(input,None).is_err(),"{input}"); }
    let s=usage::parse_usage(r#"{"five_hour":{"utilization":10,"resets_at":"not-a-date"}}"#,None).unwrap(); assert!(s.primary.resets_at.is_none());
}
#[test]
fn rate_limit_default_clamps_and_httpdate() {
    assert_eq!(usage::retry_at(NOW,None,120),NOW+120); assert_eq!(usage::retry_at(NOW,Some("1"),120),NOW+60);
    assert_eq!(usage::retry_at(NOW,Some("999999"),120),NOW+86400);
    let date=httpdate::fmt_http_date(std::time::UNIX_EPOCH+std::time::Duration::from_secs((NOW+600) as u64));
    assert_eq!(usage::retry_at(NOW,Some(&date),120),NOW+600);
    let mut b=usage::UsageBackoff::default(); assert_eq!(usage::classify_usage_http(429,NOW,Some("600"),&mut b),Err(Error::RateLimited{retry_at:NOW+600}));
    assert!(b.check(NOW+599).is_err()); assert!(b.check(NOW+600).is_ok());
    assert_eq!(usage::classify_usage_http(401,NOW,None,&mut b),Err(Error::NotConnected)); assert_eq!(usage::classify_usage_http(403,NOW,None,&mut b),Err(Error::Forbidden));
    assert!(usage::should_refresh_after_usage(401,false,true)); assert!(!usage::should_refresh_after_usage(401,true,true)); assert!(!usage::should_refresh_after_usage(429,false,true));
}
struct Fake { calls: usize, status: u16, body: &'static str }
impl usage::UsageTransport for Fake {
    fn get_usage(&mut self, endpoint:&str,bearer:&str)->Result<usage::UsageResponse,Error> {
        self.calls+=1; assert_eq!(endpoint,usage::USAGE_ENDPOINT); assert_eq!(bearer,"fake-access-a");
        Ok(usage::UsageResponse {status:self.status,retry_after:Some("600".into()),body:self.body.into()})
    }
}
#[test]
fn read_only_query_injected_transport_no_network() {
    let c=credential(); let mut transport=Fake { calls:0,status:200,body:r#"{"seven_day":{"utilization":42}}"# }; let mut b=usage::UsageBackoff::default();
    let s=usage::fetch_read_only(&mut transport,&c,usage::USAGE_ENDPOINT,NOW,&mut b).unwrap(); assert_eq!(s.primary.used,0.42); assert_eq!(transport.calls,1);
    assert_eq!(usage::fetch_read_only(&mut transport,&c,"http://127.0.0.1/",NOW,&mut b),Err(Error::UnsafeDiagnostic)); assert_eq!(transport.calls,1);
}
#[test]
fn read_only_query_preserves_csharp_utilization_precision() {
    let c = credential();
    let mut transport = Fake { calls: 0, status: 200, body: r#"{"seven_day":{"utilization":0.9999999999999999}}"# };
    let s = usage::fetch_read_only(&mut transport, &c, usage::USAGE_ENDPOINT, NOW, &mut usage::UsageBackoff::default()).unwrap();
    assert_eq!(s.primary.used.to_bits(), (0.9999999999999999_f64 / 100.0).to_bits());
    assert_eq!(transport.calls, 1);
}
#[test]
fn read_only_query_ignores_rawvalue_sentinel_for_precision() {
    let c = credential();
    let mut transport = Fake { calls: 0, status: 200,
        body: r#"{"ignored":{"$serde_json::private::RawValue":"42"},"seven_day":{"utilization":0.9999999999999999}}"# };
    let s = usage::fetch_read_only(&mut transport, &c, usage::USAGE_ENDPOINT, NOW, &mut usage::UsageBackoff::default()).unwrap();
    assert_eq!(s.primary.used.to_bits(), (0.9999999999999999_f64 / 100.0).to_bits());
    assert_eq!(transport.calls, 1);
}
#[test]
fn read_only_query_rejects_selected_object() {
    let mut transport = Fake { calls: 0, status: 200,
        body: r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"}}}"# };
    let result = usage::fetch_read_only(&mut transport, &credential(), usage::USAGE_ENDPOINT, NOW, &mut usage::UsageBackoff::default());
    assert_eq!(result, Err(Error::InvalidResponse));
    assert_eq!(transport.calls, 1);
}
#[test]
fn read_only_scope_expiry_and_rate_limit_block_requests() {
    let mut transport=Fake { calls:0,status:429,body:"{}" }; let mut b=usage::UsageBackoff::default();
    let mut r=root(None); r["claudeAiOauth"]["scopes"]=json!([]); let missing=oauth::parse_credential_value(&r).unwrap();
    assert_eq!(usage::fetch_read_only(&mut transport,&missing,usage::USAGE_ENDPOINT,NOW,&mut b),Err(Error::MissingProfileScope));
    let expired=oauth::parse_credential_value(&root(Some(NOW*1000))).unwrap();
    assert_eq!(usage::fetch_read_only(&mut transport,&expired,usage::USAGE_ENDPOINT,NOW,&mut b),Err(Error::RefreshDisabled)); assert_eq!(transport.calls,0);
    let c=credential(); assert!(usage::fetch_read_only(&mut transport,&c,usage::USAGE_ENDPOINT,NOW,&mut b).is_err());
    assert!(usage::fetch_read_only(&mut transport,&c,usage::USAGE_ENDPOINT,NOW+1,&mut b).is_err()); assert_eq!(transport.calls,1);
}
#[test]
fn diagnostic_validation_requires_separate_loopback_files() {
    static NEXT: AtomicUsize=AtomicUsize::new(0);
    let scratch=std::env::var_os("TMPDIR").expect("TMPDIR scratch must be set");
    let dir=Path::new(&scratch).join(format!("quotra-claude-test-{}-{}",std::process::id(),NEXT.fetch_add(1,Ordering::SeqCst)));
    std::fs::create_dir_all(&dir).unwrap(); let real=dir.join("default.json"); let test=dir.join("test.json");
    std::fs::write(&real,"{}").unwrap(); std::fs::write(&test,"{}").unwrap();
    assert!(usage::validate_diagnostic("http://127.0.0.1:444/",Some(&test),&real).is_ok());
    assert!(usage::validate_diagnostic("https://evil.invalid",Some(&test),&real).is_err());
    assert!(usage::validate_diagnostic("http://127.0.0.1",Some(&real),&real).is_err());
    let alias=dir.join("alias.json");
    std::fs::hard_link(&real, &alias).unwrap();
    assert!(usage::validate_diagnostic("http://127.0.0.1",Some(&alias),&real).is_err());
    assert!(usage::validate_diagnostic("http://127.0.0.1",None,&real).is_err());
    assert!(usage::validate_diagnostic("http://localhost.evil.invalid",Some(&test),&real).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}
#[test]
fn identity_and_organization_are_verified() {
    let owner=identity::Identity::new(ACCOUNT,ORG).unwrap(); assert_eq!(owner.history_id().len(),16);
    let oauth=identity::Identity::from_oauth(&json!({"account":{"uuid":ACCOUNT},"organization":{"uuid":ORG}})).unwrap(); assert_eq!(owner,oauth);
    assert!(identity::Identity::from_oauth(&json!({"account":{"email":"x@y"},"organization":{"uuid":ORG}})).is_none());
    let orgs=json!([{"uuid":ORG,"capabilities":["chat"]},{"uuid":ACCOUNT,"capabilities":["api"]}]);
    assert_eq!(identity::select_organization(&orgs,None).unwrap(),ORG);
    assert!(identity::select_organization(&orgs,Some(ACCOUNT)).is_err());
    assert!(identity::select_organization(&json!([{"uuid":ORG},{"uuid":ACCOUNT}]),None).is_err());
}
#[test]
fn fallback_owner_and_session_safety() {
    let owner=identity::Identity::new(ACCOUNT,ORG).unwrap(); let other=identity::Identity::new(ORG,ORG).unwrap();
    assert_eq!(identity::validate_desktop_owner(true,None,Some(&other)),Err(Error::NotConnected));
    assert_eq!(identity::validate_desktop_owner(true,Some(&owner),Some(&other)),Err(Error::AccountChanged));
    assert!(identity::validate_desktop_owner(true,Some(&owner),Some(&owner)).is_ok());
    assert!(identity::validate_cli_owner(true,None,Some(ACCOUNT),Some(ORG),None).is_err());
    assert!(identity::validate_cli_owner(false,None,None,None,None).is_err());
    assert!(identity::validate_cli_owner(true,Some(&owner),Some(ACCOUNT),Some(ORG),None).is_ok());
    assert!(identity::validate_session("fake-session-123").is_ok());
    for bad in ["short", "fake-session;evil", "fake-session\r\nX", "fake-session,other"] { assert!(identity::validate_session(bad).is_err()); }
}
#[test]
fn statusline_fresh_sample_session_binding_and_secrets() {
    let creds=b"synthetic-credential-a"; let fp=quotra_claude::fingerprint(creds);
    let data=json!({"session_id":"session_123", "model":{"display_name":"Fixture model"}, "prompt":"SECRET-PROMPT", "token":"SECRET-TOKEN", "rate_limits":{"five_hour":{"used_percentage":12,"resets_at":NOW+3600},"seven_day":{"used_percentage":42,"resets_at":NOW+86400}}});
    assert_eq!(statusline::display_line(&data.to_string()).unwrap(), "Fixture model | 5h: 12% | 7d: 42%");
    assert_eq!(statusline::display_line(r#"{"rate_limits":{"seven_day":{"used_percentage":42.1}}}"#).unwrap(), "7d: 42.1%");
    let (_, sample)=statusline::collect_sample(&data.to_string(),creds,Some(&fp),now()).unwrap();
    assert!(!sample.to_string().contains("SECRET"));
    let s=statusline::read_sample(&sample.to_string(),creds,now()).unwrap(); assert_eq!(s.primary.used,0.42); assert_eq!(s.secondary.unwrap().used,0.12); assert_eq!(s.captured_at,Some(now()));
    assert!(statusline::read_sample(&sample.to_string(),b"synthetic-credential-b",now()).is_none());
    assert!(statusline::collect_sample(&data.to_string(),b"synthetic-credential-b",Some(&fp),now()).is_err());
    assert!(!statusline::valid_session_id("../escape"));
}
#[test]
fn statusline_rejects_stale_future_and_invalid_windows() {
    let creds=b"fixture"; let data=json!({"session_id":"abc", "rate_limits":{"five_hour":{"used_percentage":20,"resets_at":NOW+100}, "seven_day":{"used_percentage":40,"resets_at":NOW+60}}});
    let (_,mut sample)=statusline::collect_sample(&data.to_string(),creds,None,now()).unwrap();
    assert!(statusline::read_sample(&sample.to_string(),creds,now()+chrono::Duration::seconds(121)).is_none());
    assert!(statusline::read_sample(&sample.to_string(),creds,now()-chrono::Duration::seconds(6)).is_none());
    sample["seven_day"]["resets_at"]=json!(NOW-1); assert_eq!(statusline::read_sample(&sample.to_string(),creds,now()).unwrap().primary_label,"5시간");
    sample["five_hour"]["used_percentage"]=json!(101); assert!(statusline::read_sample(&sample.to_string(),creds,now()).is_none());
    assert!(statusline::read_sample(&" ".repeat(16385),creds,now()).is_none());
}
#[test]
fn statusline_settings_never_clobber_other_command() {
    let settings=json!({"permissions":{"allow":["Read"]}}); let installed=statusline::install_settings(&settings,"managed").unwrap();
    assert_eq!(installed["permissions"],settings["permissions"]); assert_eq!(statusline::install_settings(&installed,"managed").unwrap(),installed);
    assert_eq!(statusline::remove_settings(&installed,"managed").unwrap(),settings);
    let user=json!({"statusLine":{"command":"other","padding":3}}); assert!(statusline::install_settings(&user,"managed").is_err()); assert_eq!(statusline::remove_settings(&user,"managed").unwrap(),user);
}
#[test]
fn cli_auth_subscription_identity_and_aliases() {
    let payload=json!({"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max","apiProvider":"firstParty","accountUuid":ACCOUNT,"organizationUuid":ORG,"email":"person@example.test"});
    let a=cli::parse_auth_status(&payload.to_string(),"C:/fixture").unwrap(); assert!(a.is_subscription_login()); assert!(a.has_stable_identity());
    let mut b=payload.clone(); b["authMethod"]=json!("api_key"); assert!(!cli::parse_auth_status(&b.to_string(),"C:/fixture").unwrap().is_subscription_login());
    b=payload.clone(); b["account_uuid"]=json!(ORG); assert!(cli::parse_auth_status(&b.to_string(),"C:/fixture").is_err());
    b=payload.clone(); b["configDirectory"]=json!("C:/other"); assert!(cli::parse_auth_status(&b.to_string(),"C:/fixture").is_err());
    assert!(!cli::parse_auth_status(r#"{"loggedIn":false}"#,"C:/fixture").unwrap().is_subscription_login());
}
#[test]
fn cli_usage_sections_and_remaining() {
    let capture="Current session\n80% remaining\nCurrent week (all models)\n25% remaining\nExtra usage\n73% used\nCurrent week (Sonnet only)\n88% used";
    let s=cli::parse_usage_capture(capture,now()).unwrap(); assert_eq!(s.primary.used,0.75); assert_eq!(s.secondary.unwrap().used,0.20); assert!(s.primary.resets_at.is_none());
    let s=cli::parse_usage_capture("\x1b[32mCurrent session\x1b[0m\n12% used\nCurrent week (all models)\n42% used",now()).unwrap(); assert_eq!(s.primary.used,0.42);
}
#[test]
fn cli_rejects_ambiguous_partial_or_hostile_capture() {
    for capture in ["Current session\n12% used\nCurrent week (all models)\n", "Current session\n12% used\nCurrent session\n15% used\nCurrent week (all models)\n20% used", "Current session\n12% used\n20% remaining\nCurrent week (all models)\n20% used", "Current session\n101% used\nCurrent week (all models)\n20% used", "Current session\n-1% used\nCurrent week (all models)\n20% used", "Current session\n12% used of 50%\nCurrent week (all models)\n20% used", "Current session\n12% used\nCurrent week (all models)\n40% used\x1b[31", "Current session\n12% used\nCurrent week (all models)\n40% used\x1b]8;;unfinished", "Current session\n12% used\nCurrent week (all models)\n42% used\n\x1b]8;;https://evil.invalid\x07Injected 99% used"] { assert!(cli::parse_usage_capture(capture,now()).is_none(),"{capture:?}"); }
}
#[test]
fn cli_environment_prompt_and_dialogs_fail_closed() {
    let env=cli::probe_environment([("ANTHROPIC_API_KEY","secret"),("Node_Options","evil"),("PATH","system"),("CLAUDE_CODE_FOO","evil")],"C:/fixture");
    assert!(!env.contains_key("ANTHROPIC_API_KEY") && !env.contains_key("Node_Options") && !env.contains_key("CLAUDE_CODE_FOO")); assert_eq!(env.get("CLAUDE_CONFIG_DIR").unwrap(),"C:/fixture");
    assert!(cli::contains_unattended_dialog("Do you trust this folder?"));
    assert!(cli::is_ready_prompt_capture("Welcome\n❯\n────────\n? for shortcuts",1));
    assert!(!cli::is_ready_prompt_capture("Welcome\n❯ Yes\n? for shortcuts",1));
    assert!(!cli::is_ready_prompt_capture("Welcome\n❯\nDo you trust this folder?",1));
}

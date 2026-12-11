use quotra_providers::{auth::CredentialStore,codex,command_code as cc,http::{Request,Response,Transport,validate_base},opencode,ProviderError};
use chrono::{TimeZone,Utc};
use serde_json::{json,Value};
use std::{cell::RefCell, collections::VecDeque};

struct Mock { replies:RefCell<VecDeque<Result<Response,ProviderError>>>, requests:RefCell<Vec<(String,String,String,Option<String>,Option<String>)>> }
impl Mock {fn new(replies:Vec<(u16,&str)>)->Self{Self{replies:RefCell::new(replies.into_iter().map(|(status,body)|Ok(Response{status,body:body.into()})).collect()),requests:RefCell::new(Vec::new())}}}
impl Transport for Mock {fn get(&self,r:Request<'_>)->Result<Response,ProviderError>{self.requests.borrow_mut().push((r.url.into(),r.bearer.into(),r.user_agent.unwrap_or("").into(),r.originator.map(String::from),r.account_id.map(String::from)));self.replies.borrow_mut().pop_front().expect("unexpected HTTP")}}
struct Store(Option<String>);
impl CredentialStore for Store {fn load(&self,_:&str)->Result<Option<String>,ProviderError>{Ok(self.0.clone())}fn save(&self,_:&str,_:&str)->Result<(),ProviderError>{panic!("unexpected vault write")}fn delete(&self,_:&str)->Result<(),ProviderError>{panic!("unexpected vault delete")}}
fn now()->chrono::DateTime<Utc>{Utc.with_ymd_and_hms(2026,10,12,0,0,0).unwrap()}
const CREDITS:&str=r#"{"data":{"credits":{"monthlyCredits":60,"purchasedCredits":1000},"windowLimits":{"weekly":{"used":90,"cap":100,"resetAt":1800000000000},"fiveHour":{"used":0,"cap":20,"resetAt":"2027-01-15T08:00:00Z"}}}}"#;
const SUB:&str=r#"{"data":{"planId":"individual-pro-v1","status":"active","currentPeriodEnd":"2027-02-02T00:00:00Z"}}"#;
const KEY:&str="fake-commandcode-key";

#[test] fn codex_real_two_windows_and_limit_context(){let u=codex::parse(r#"{"plan_type":"plus","rate_limit":{"secondary_window":{"used_percent":12.5,"limit_window_seconds":18000,"reset_after_seconds":3600},"primary_window":{"used_percent":63,"limit_window_seconds":604800,"reset_after_seconds":500000},"limit_reached":false}}"#,now()).unwrap();assert_eq!((u.weekly_used,u.session_used,u.weekly_resets_in,u.session_resets_in,u.limit_reached,u.plan.as_str()),(Some(0.63),Some(0.125),Some(500000.0),Some(3600.0),Some(false),"plus"));assert_eq!(u.windows_summary,"10080m:63%, 300m:12.5%");}
#[test] fn codex_aliases_longest_clamp_and_epoch(){let u=codex::parse(&format!(r#"{{"quota":[{{"used":"0.42","window_hours":168,"resets_at":{}}},{{"utilization":37,"window_minutes":4320}},{{"used":12,"window_hours":5}},{{"used_percent":137,"window_minutes":1}}]}}"#,now().timestamp()+172800),now()).unwrap();assert_eq!(u.weekly_used,Some(0.42));assert_eq!(u.session_used,Some(0.12));assert_eq!(u.weekly_resets_in,Some(172800.0));let past=codex::parse(r#"{"used_percent":137,"window_minutes":4320,"reset_at":1}"#,now()).unwrap();assert_eq!(past.weekly_used,Some(1.0));assert_eq!(past.weekly_resets_in,Some(0.0));}
#[test] fn codex_rpc_low_percent_session_only_and_errors(){let u=codex::parse(r#"{"planType":"plus","primary":{"usedPercent":1,"windowDurationMins":300},"secondary":{"usedPercent":0.5,"windowDurationMins":10080}}"#,now()).unwrap();assert_eq!(u.session_used,Some(0.01));assert_eq!(u.weekly_used,Some(0.005));let session=codex::parse(r#"{"used_percent":20,"window_seconds":18000}"#,now()).unwrap().snapshot(now(),"ok");assert_eq!(session.history_key.as_deref(),Some("codex-session"));assert_eq!(session.primary.unwrap().used,0.2);assert!(session.secondary.is_none());for input in ["not json",r#"{"used_percent":42}"#,r#"{"used":-1,"window_minutes":4}"#]{assert!(codex::parse(input,now()).is_err())}}
#[test] fn codex_bucket_never_uses_other_product(){let v=json!({"rateLimitsByLimitId":{"other":{"used":1}},"rateLimits":{"limitId":"codex"}});assert!(codex::select_bucket(&v).is_err());let v=json!({"rateLimitsByLimitId":{"codex":{"usedPercent":2}},"rateLimits":{"limitId":"other"}});assert_eq!(codex::select_bucket(&v).unwrap()["usedPercent"],2);assert!(codex::select_bucket(&json!({"rateLimits":{"limitId":"other"}})).is_err());assert!(codex::select_bucket(&json!({"rateLimitsByLimitId":{},"rateLimits":{}})).is_ok());}
#[test] fn codex_credentials_safe_parse(){assert!(codex::Credential::from_json(r#"{"OPENAI_API_KEY":"secret"}"#).unwrap().is_none());assert!(codex::Credential::from_json("broken secret").err().unwrap().to_string().find("secret").is_none());assert!(codex::Credential::from_json(r#"{"tokens":{"access_token":"synthetic","account_id":"test"}}"#).unwrap().is_some());}
#[test] fn codex_http_fallback_and_precedence(){let dir=std::env::temp_dir().join("quotra-providers-synthetic"); std::fs::create_dir_all(&dir).unwrap(); let file=dir.join(format!("quotra-synthetic-{}.json",std::process::id()));std::fs::write(&file,r#"{"tokens":{"access_token":"fake-token","account_id":"fake-account"}}"#).unwrap();let mock=Mock::new(vec![(403,"fake-token"),(200,r#"{"used_percent":10,"window_minutes":10080}"#)]);let r=codex::fetch_http(&mock,codex::DEFAULT_HOST,&file,now());assert!(r.ok());assert_eq!(mock.requests.borrow().len(),2);assert_eq!(mock.requests.borrow()[1].4.as_deref(),Some("fake-account"));let mock=Mock::new(vec![(429,"fake-token"),(401,"fake-token")]);let r=codex::fetch_http(&mock,codex::DEFAULT_HOST,&file,now());assert_eq!(r.status,codex::FetchStatus::RateLimited);assert!(!r.detail.contains("fake-token"));let mock=Mock::new(vec![(200,"fake-token"),(200,"{}")]);let r=codex::fetch_http(&mock,codex::DEFAULT_HOST,&file,now());assert_eq!(r.status,codex::FetchStatus::SchemaChanged);assert_eq!(mock.requests.borrow().len(),2);std::fs::remove_file(file).unwrap();}

#[test]
fn codex_http_skips_successful_responses_without_usage() {
    let credential = codex::Credential::from_json(r#"{"tokens":{"access_token":"synthetic"}}"#)
        .unwrap().unwrap();
    let valid = r#"{"rate_limit":{"primary_window":{"used_percent":52,"limit_window_seconds":604800}}}"#;
    for body in ["<!doctype html><html></html>", "{}", ""] {
        let mock = Mock::new(vec![(200, body), (200, valid)]);
        let result = codex::fetch_http_with_credential(&mock, codex::DEFAULT_HOST, &credential, now());
        assert_eq!(result.status, codex::FetchStatus::Ok);
        assert_eq!(result.usage.unwrap().weekly_used, Some(0.52));
        assert_eq!(result.raw_json.as_deref(), Some(valid));
        assert_eq!(result.endpoint, "https://chatgpt.com/backend-api/wham/usage");
        assert_eq!(mock.requests.borrow().len(), 2);
    }
}
#[test] fn codex_http_duplicate_windows_keep_first_tie(){
    let dir=std::env::temp_dir().join(format!("quotra-order-http-{}",std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file=dir.join("auth.json");
    std::fs::write(&file,r#"{"tokens":{"access_token":"synthetic"}}"#).unwrap();
    let body=r#"{"quota":{"used_percent":20,"window_minutes":10080},"quota":{"used_percent":80,"window_minutes":10080}}"#;
    let mock=Mock::new(vec![(200,body)]);
    let result=codex::fetch_http(&mock,codex::DEFAULT_HOST,&file,now());
    assert!(result.ok());
    let usage=result.usage.unwrap();
    assert_eq!(usage.weekly_used,Some(0.2));
    assert_eq!(usage.windows_summary,"10080m:20%, 10080m:80%");
    assert_eq!(result.raw_json.as_deref(),Some(body));
    std::fs::remove_dir_all(dir).unwrap();
}
#[test] fn guard_remote_and_redirect_policy(){for u in ["https://example.com","http://localhost.evil.test","http://127.0.0.1@evil.test","file:///localhost"]{assert!(validate_base(u,cc::DEFAULT_BASE).is_err());}for u in ["http://127.0.0.1:9000","http://localhost:9000","http://[::1]:90"]{assert!(validate_base(u,cc::DEFAULT_BASE).is_ok());}}
#[test] fn command_code_three_requests_and_org(){let mock=Mock::new(vec![(200,r#"{"data":{"org":{"id":"org/test &"}}}"#),(200,CREDITS),(200,SUB)]);let s=cc::fetch_with_key(&mock,cc::DEFAULT_BASE,&format!(" {KEY} ")).unwrap();assert_eq!(s.primary.as_ref().unwrap().used,0.25);assert_eq!(s.secondary.as_ref().unwrap().used,0.0);assert_eq!(s.primary.as_ref().unwrap().resets_at.unwrap().to_rfc3339(),"2027-02-02T00:00:00+00:00");assert_eq!(s.secondary.as_ref().unwrap().resets_at.unwrap().to_rfc3339(),"2027-01-15T08:00:00+00:00");let requests=mock.requests.borrow();assert_eq!(requests.len(),3);assert_eq!(requests[1].0,"https://api.commandcode.ai/alpha/billing/credits?orgId=org%2Ftest%20%26");assert!(requests.iter().all(|r|r.1==KEY && r.2=="cli"));assert!(!s.note.unwrap().contains(KEY));}
#[test] fn command_code_missing_and_invalid_never_request(){let mock=Mock::new(vec![]);for k in [None,Some("  ".into())]{let s=cc::fetch_saved(&mock,&Store(k),cc::DEFAULT_BASE).unwrap();assert!(s.primary.is_none());}for k in ["","  ","bad key","bad\r\nkey"]{assert!(cc::fetch_with_key(&mock,cc::DEFAULT_BASE,k).is_err())}assert!(cc::fetch_with_key(&mock,"https://evil.test",KEY).is_err());assert_eq!(mock.requests.borrow().len(),0);}
#[test] fn command_code_status_and_schema_redact(){for status in [401,403,429,500,200]{let mock=Mock::new(vec![(200,"{}"),(status,KEY)]);let e=cc::fetch_with_key(&mock,cc::DEFAULT_BASE,KEY).unwrap_err();assert!(e.to_string().contains("Command Code"));assert!(!e.to_string().contains(KEY));}}
#[test] fn command_code_plans_unknown_inactive_and_bad_balance(){let credits:Value=serde_json::from_str(CREDITS).unwrap();for (id,cap) in [("individual-pro",30.0),("individual-pro-v1",80.0),("individual-go",10.0),("individual-go-v1",10.0),("individual-goat",70.0),("individual-max",150.0),("individual-ultra",300.0),("teams-pro",40.0),("individual-provider",15.0)]{let c=json!({"credits":{"monthlyCredits":1}});let s=cc::parse_usage(&c,&json!({"planId":id,"status":"active"}),"ABC").unwrap();assert!((s.primary.unwrap().used-(1.0-1.0/cap)).abs()<1e-10)}for sub in [json!({"planId":"custom-enterprise","status":"active"}),json!({"planId":"individual-pro-v1","status":"canceled"}),json!({})]{let s=cc::parse_usage(&credits,&sub,"ABC").unwrap();assert!(s.primary.is_none());assert_eq!(s.secondary.unwrap().used,0.0);}for bad in [json!(null),json!("60"),json!(-1),json!(true)]{assert!(cc::parse_usage(&json!({"credits":{"monthlyCredits":bad}}),&json!({}),"ABC").is_err())}}
#[test] fn command_code_reset_epoch_and_boost(){let credits:Value=serde_json::from_str(CREDITS).unwrap();for t in [1801526400_i64,1801526400000_i64]{let s=cc::parse_usage(&credits,&json!({"planId":"individual-pro-v1","status":"active","currentPeriodEnd":t}),"ABC").unwrap();assert_eq!(s.primary.unwrap().resets_at.unwrap().timestamp(),1801526400)}let s=cc::parse_usage(&json!({"credits":{"monthlyCredits":100}}),&json!({"planId":"individual-pro-v1","status":"active"}),"ABC").unwrap();assert!(s.primary.is_none())}
// Oracle: pinned CommandCodeUsageSource.ParseUsage, called with synthetic JSON.
// Both subscription.currentPeriodEnd and windowLimits.fiveHour.resetAt feed snapshots.
#[test]
fn command_code_reset_epoch_respects_dotnet_date_range_in_fetch() {
    let cases = [
        ("0", None),
        ("1", Some(1_000)),
        ("253402300799", Some(253_402_300_799_000)),
        ("253402300800", None),
        ("999999999999", None),
        ("1000000000000", Some(1_000_000_000_000)),
        ("253402300799999", Some(253_402_300_799_999)),
        ("253402300800000", None),
        ("9223372036854775807", None),
        ("1.0", None),
        ("null", None),
    ];
    for (token, expected) in cases {
        let credits = r#"{"data":{"credits":{"monthlyCredits":60},"windowLimits":{"fiveHour":{"used":2,"cap":10,"resetAt":TOKEN}}}}"#.replace("TOKEN", token);
        let sub = r#"{"data":{"planId":"individual-pro-v1","status":"active","currentPeriodEnd":TOKEN}}"#.replace("TOKEN", token);
        let mock = Mock::new(vec![(200, r#"{"data":{"org":{"id":"synthetic-org"}}}"#), (200, &credits), (200, &sub)]);
        let snapshot = cc::fetch_with_key(&mock, cc::DEFAULT_BASE, KEY).unwrap();
        let primary = snapshot.primary.unwrap();
        let secondary = snapshot.secondary.unwrap();
        assert_eq!(primary.used, 0.25, "{token}");
        assert_eq!(secondary.used, 0.2, "{token}");
        assert_eq!(primary.resets_at.map(|t| t.timestamp_millis()), expected, "primary: {token}");
        assert_eq!(secondary.resets_at.map(|t| t.timestamp_millis()), expected, "secondary: {token}");
        assert_eq!(mock.requests.borrow().len(), 3);
    }
}
#[test] fn opencode_original_parser_fixture(){let v=json!({"weekly":{"percent":25,"resetsAt":1800000000_i64},"rolling":{"percent":0,"resetsAt":1800000000000_i64},"monthly":{"percent":150},"bad":{"percent":null}});let w=opencode::parse_window(&v,"weekly").unwrap().unwrap();let r=opencode::parse_window(&v,"rolling").unwrap().unwrap();assert_eq!(w.used,0.25);assert_eq!(r.used,0.0);assert_eq!(w.resets_at,r.resets_at);assert_eq!(opencode::parse_window(&v,"monthly").unwrap().unwrap().used,1.0);assert!(opencode::parse_window(&v,"bad").unwrap().is_none());assert!(opencode::parse_window(&v,"missing").unwrap().is_none());}
#[test] fn opencode_fetch_and_errors(){let mock=Mock::new(vec![(200,r#"{"usage":{"monthly":{"percent":30,"resetsAt":1800000000}}}"#)]);let s=opencode::fetch_with_key(&mock,"  fake-key  ").unwrap();assert_eq!(s.primary.unwrap().used,0.3);assert_eq!(mock.requests.borrow()[0].0,opencode::USAGE_URL);assert_eq!(mock.requests.borrow()[0].1,"fake-key");for status in [401,403,429,500]{let mock=Mock::new(vec![(status,"fake-key")]);assert!(!opencode::fetch_with_key(&mock,"fake-key").unwrap_err().to_string().contains("fake-key"));}assert!(opencode::parse_usage(r#"{"usage":{"monthly":{"percent":10,"resetsAt":1e100}}}"#).is_err());}

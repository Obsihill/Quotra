use quotra_claude::{desktop::{self, Request, Session, SessionSource, Transport, Response}, identity::Identity, usage::UsageBackoff, Error};
use serde_json::json;

const ACCOUNT: &str = "11111111-1111-4111-8111-111111111111";
const ORG: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const NOW: i64 = 1_800_000_000;
struct Source { token_before: Option<&'static str>, token_after: Option<&'static str>,
    first_session: Option<Session>, second_session: Option<Session>, token_reads: usize, session_reads: usize }
impl Source {
    fn standard() -> Self {
        let session = Some(Session::new("fixture-session-key".into(),Some(ORG.into())).unwrap());
        Self { token_before: Some("fixture-token-hash"), token_after: Some("fixture-token-hash"),
            first_session: session.clone(), second_session: session, token_reads: 0, session_reads: 0 }
    }
}
impl SessionSource for Source {
    fn code_token_hash(&mut self) -> Result<Option<String>, Error> {
        self.token_reads += 1;
        Ok(if self.token_reads == 1 {self.token_before} else {self.token_after}.map(str::to_owned))
    }
    fn read_session(&mut self) -> Result<Option<Session>, Error> {
        self.session_reads += 1;
        Ok(if self.session_reads == 1 {self.first_session.clone()} else {self.second_session.clone()})
    }
}
struct Fake { requests: Vec<Request>, orgs: String, account: String, usage: String, fail_at: Option<(usize,u16)> }
impl Fake {
    fn standard() -> Self { Self { requests: vec![], orgs: json!([{"uuid": ORG,"capabilities":["chat"]}]).to_string(), account: json!({"uuid":ACCOUNT}).to_string(), usage: json!({"seven_day":{"utilization":42},"five_hour":{"utilization":12}}).to_string(), fail_at: None } }
}
impl Transport for Fake {
    fn get(&mut self, request: &Request, session: &str) -> Result<Response, Error> {
        assert_eq!(session,"fixture-session-key");
        let url=request.url().unwrap(); assert!(url.starts_with("https://claude.ai/api/"));
        self.requests.push(request.clone());
        let status = self.fail_at.filter(|(n,_)| *n == self.requests.len()).map_or(200, |(_,s)| s);
        let body = match request { Request::Organizations=>&self.orgs,Request::Account=>&self.account,Request::Usage(_)=>&self.usage };
        Ok(Response {status,retry_after:Some("120".into()),body:body.clone()})
    }
}
fn owner()->Identity { Identity::new(ACCOUNT,ORG).unwrap() }
#[test]
fn desktop_fixture_flow_binds_server_owner_and_rechecks() {
    let mut source=Source::standard(); let mut transport=Fake::standard(); let mut backoff=UsageBackoff::default();
    let result=desktop::fetch(&mut source,&mut transport,true,Some(&owner()),NOW,&mut backoff).unwrap();
    assert_eq!(result.primary.used,0.42); assert_eq!(result.secondary.unwrap().used,0.12);
    assert!(result.history_key.starts_with("claude-desktop-"));
    assert_eq!(transport.requests,vec![Request::Organizations,Request::Account,Request::Usage(ORG.to_owned())]);
    assert_eq!(source.token_reads,2); assert_eq!(source.session_reads,2);
    assert!(!format!("{:?}",source.first_session.unwrap()).contains("fixture-session"));
}
#[test]
fn desktop_usage_rounds_percentage_like_csharp() {
    let mut source = Source::standard();
    let mut transport = Fake::standard();
    transport.usage = r#"{"seven_day":{"utilization":0.9999999999999999}}"#.into();
    let snapshot = desktop::fetch(&mut source, &mut transport, true, Some(&owner()), NOW, &mut UsageBackoff::default()).unwrap();
    assert_eq!(snapshot.primary.used.to_bits(), (0.9999999999999999_f64 / 100.0).to_bits());
}
#[test]
fn desktop_usage_ignores_rawvalue_sentinel_for_precision() {
    let mut source = Source::standard();
    let mut transport = Fake::standard();
    transport.usage = r#"{"seven_day":{"ignored":{"$serde_json::private::RawValue":"42"},"utilization":0.9999999999999999}}"#.into();
    let snapshot = desktop::fetch(&mut source, &mut transport, true, Some(&owner()), NOW, &mut UsageBackoff::default()).unwrap();
    assert_eq!(snapshot.primary.used.to_bits(), (0.9999999999999999_f64 / 100.0).to_bits());
    assert_eq!(transport.requests.len(), 3);
}
#[test]
fn desktop_usage_rejects_selected_object() {
    let mut source = Source::standard();
    let mut transport = Fake::standard();
    transport.usage = r#"{"seven_day":{"utilization":42},"five_hour":{"utilization":{"$serde_json::private::RawValue":"42"}}}"#.into();
    assert_eq!(desktop::fetch(&mut source, &mut transport, true, Some(&owner()), NOW, &mut UsageBackoff::default()), Err(Error::InvalidResponse));
    assert_eq!(transport.requests.len(), 3);
}
#[test]
fn desktop_unverified_and_unreadable_code_login_fail_before_request() {
    let mut source=Source::standard(); let mut transport=Fake::standard(); let mut backoff=UsageBackoff::default();
    assert_eq!(desktop::fetch(&mut source,&mut transport,true,None,NOW,&mut backoff),Err(Error::NotConnected));
    assert!(transport.requests.is_empty());
    let mut source=Source::standard(); source.token_before=None;
    assert_eq!(desktop::fetch(&mut source,&mut transport,true,Some(&owner()),NOW,&mut backoff),Err(Error::NotConnected));
    assert!(transport.requests.is_empty());
}
#[test]
fn desktop_mismatched_or_unverified_owner_does_not_request_usage() {
    let mut source=Source::standard(); let mut transport=Fake::standard(); transport.account=json!({"uuid":ORG}).to_string(); let mut backoff=UsageBackoff::default();
    assert_eq!(desktop::fetch(&mut source,&mut transport,true,Some(&owner()),NOW,&mut backoff),Err(Error::AccountChanged));
    assert_eq!(transport.requests.len(),2);
    let mut source=Source::standard(); let mut transport=Fake::standard(); transport.orgs=json!([{"uuid":ACCOUNT}]).to_string();
    assert_eq!(desktop::fetch(&mut source,&mut transport,true,Some(&owner()),NOW,&mut backoff),Err(Error::AccountChanged));
    assert_eq!(transport.requests.len(),1);
}
#[test]
fn desktop_rejects_inflight_token_or_session_change() {
    for token_changed in [true,false] {
        let mut source=Source::standard();
        if token_changed { source.token_after=Some("different-hash"); } else { source.second_session=Some(Session::new("different-session".into(),Some(ORG.into())).unwrap()); }
        let mut transport=Fake::standard();
        assert_eq!(desktop::fetch(&mut source,&mut transport,true,Some(&owner()),NOW,&mut UsageBackoff::default()),Err(Error::AccountChanged));
    }
}
#[test]
fn desktop_without_code_credentials_requires_unique_chat_org() {
    let mut source=Source::standard(); source.token_before=None; source.token_after=None;
    let mut transport=Fake::standard();
    assert!(desktop::fetch(&mut source,&mut transport,false,None,NOW,&mut UsageBackoff::default()).is_ok());
    let mut source=Source::standard(); source.token_before=None; source.token_after=None; source.first_session=Some(Session::new("fixture-session-key".into(),None).unwrap());
    let mut transport=Fake::standard(); transport.orgs=json!([{"uuid":ORG},{"uuid":ACCOUNT}]).to_string();
    assert_eq!(desktop::fetch(&mut source,&mut transport,false,None,NOW,&mut UsageBackoff::default()),Err(Error::AmbiguousOrganization));
    assert_eq!(transport.requests.len(),1);
}
#[test]
fn desktop_rate_limit_stops_following_requests() {
    let mut source=Source::standard(); let mut transport=Fake::standard(); transport.fail_at=Some((2,429)); let mut backoff=UsageBackoff::default();
    assert_eq!(desktop::fetch(&mut source,&mut transport,true,Some(&owner()),NOW,&mut backoff),Err(Error::RateLimited{retry_at:NOW+120}));
    assert_eq!(transport.requests.len(),2);
    assert_eq!(desktop::fetch(&mut source,&mut transport,true,Some(&owner()),NOW+1,&mut backoff),Err(Error::RateLimited{retry_at:NOW+120}));
    assert_eq!(transport.requests.len(),2);
}
#[test]
fn desktop_rejects_unsafe_session_and_endpoint_injection() {
    assert!(Session::new("x\r\nCookie:evil".into(),None).is_err());
    assert!(Request::Usage("../../evil?x".into()).url().is_err());
    assert_eq!(Request::Usage(ORG.into()).url().unwrap(),format!("https://claude.ai/api/organizations/{ORG}/usage"));
}

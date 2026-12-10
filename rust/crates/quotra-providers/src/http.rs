//! Inject a transport for deterministic tests. Real transport disables redirects.
use crate::ProviderError;
use std::{net::IpAddr, time::Duration};
use url::{Host, Url};

pub struct Request<'a> { pub url: &'a str, pub bearer: &'a str, pub user_agent: Option<&'a str>, pub originator: Option<&'a str>, pub account_id: Option<&'a str>, pub timeout: Duration }
pub struct Response { pub status: u16, pub body: String }
pub trait Transport { fn get(&self, request: Request<'_>) -> Result<Response, ProviderError>; }

pub struct HttpTransport { client: reqwest::blocking::Client }
impl HttpTransport {
    pub fn new() -> Result<Self, ProviderError> {
        Ok(Self { client: reqwest::blocking::Client::builder().redirect(reqwest::redirect::Policy::none()).build().map_err(|_| ProviderError("HTTP client initialization failed".into()))? })
    }
}
impl Transport for HttpTransport {
    fn get(&self, r: Request<'_>) -> Result<Response, ProviderError> {
        let mut q = self.client.get(r.url).timeout(r.timeout).bearer_auth(r.bearer).header("Accept", "application/json");
        if let Some(v) = r.user_agent { q = q.header("User-Agent", v); }
        if let Some(v) = r.originator { q = q.header("originator", v); }
        if let Some(v) = r.account_id.filter(|s| !s.trim().is_empty()) { q = q.header("chatgpt-account-id", v); }
        let response = q.send().map_err(|e| ProviderError(if e.is_timeout() { "HTTP timeout" } else { "HTTP request failed" }.into()))?;
        let status = response.status().as_u16();
        let body = response.text().map_err(|_| ProviderError("HTTP response read failed".into()))?;
        Ok(Response { status, body })
    }
}
/// Default URLs are pinned; all overrides must be loopback HTTP(S), with no user info.
pub fn validate_base(base: &str, default: &str) -> Result<(), ProviderError> {
    let u = Url::parse(base).map_err(|_| ProviderError("진단 URL은 로컬 루프백 주소만 허용합니다.".into()))?;
    if !u.username().is_empty() || u.password().is_some() || u.query().is_some() || u.fragment().is_some() { return Err(ProviderError("잘못된 진단 URL".into())); }
    if base.eq_ignore_ascii_case(default) { return Ok(()); }
    let loopback = match u.host() { Some(Host::Domain(s)) => s.eq_ignore_ascii_case("localhost"), Some(Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(), Some(Host::Ipv6(ip)) => ip.is_loopback(), None => false };
    if matches!(u.scheme(), "http" | "https") && loopback { Ok(()) } else { Err(ProviderError("진단 URL은 로컬 루프백 주소(http/https)만 허용합니다.".into())) }
}

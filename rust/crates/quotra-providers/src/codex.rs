//! Codex HTTP and app-server retrieval, with injectable clocks and HTTP.
use crate::{http::{self, Request, Transport}, ProviderError, ProviderSnapshot, WindowUsage};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{json, Value};
use std::{io::{BufRead, BufReader, Read, Write}, path::{Path, PathBuf}, process::{Command, Stdio}, sync::mpsc, time::{Duration, Instant}};

#[path = "codex_json.rs"]
mod codex_json;
use codex_json::Node;

pub const DEFAULT_HOST: &str = "https://chatgpt.com";
pub const CANDIDATE_PATHS: [&str; 2] = ["/api/codex/usage", "/backend-api/wham/usage"];
pub const SESSION_WINDOW_MAX_MINUTES: f64 = 4320.0;
#[derive(Clone, Debug, PartialEq)]
pub struct CodexUsage { pub weekly_used: Option<f64>, pub session_used: Option<f64>, pub weekly_resets_in: Option<f64>, pub session_resets_in: Option<f64>, pub plan: String, pub limit_reached: Option<bool>, pub windows_summary: String }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchStatus { Ok, NoCredential, Expired, RateLimited, NetworkError, SchemaChanged }
/// raw_json is intentionally retained for schema diagnostics, as in the original;
/// treat it as sensitive and never log it without redaction.
pub struct FetchResult { pub status: FetchStatus, pub usage: Option<CodexUsage>, pub detail: String, pub endpoint: String, pub raw_json: Option<String> }
impl FetchResult { pub fn ok(&self) -> bool { self.status == FetchStatus::Ok && self.usage.is_some() } fn fail(status: FetchStatus, detail: impl Into<String>) -> Self { Self { status, usage: None, detail: detail.into(), endpoint: String::new(), raw_json: None } } }
struct Window { used: f64, minutes: f64, reset: Option<f64>, limit: Option<bool> }
fn number(v: &Node, k: &str) -> Option<f64> {
    let n = v.get(k)?;
    n.as_f64().or_else(|| {
        let text = n.as_str()?.trim();
        // Rust accepts "inf" but invariant .NET double.TryParse does not. It
        // must be skipped so a later, valid numeric alias can be considered.
        let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
        if unsigned.eq_ignore_ascii_case("inf") { return None; }
        text.parse().ok()
    })
}
fn first_number(v: &Node, names: &[&str]) -> Option<f64> { names.iter().find_map(|n| number(v, n)) }
fn collect(v: &Node, context: Option<bool>, now: i64, found: &mut Vec<Window>) {
    if let Some(m) = v.as_object() {
        let context = v.get("limit_reached").and_then(Node::as_bool).or(context);
        let used = ["used_percent", "usedPercent", "utilization", "used", "percent_used"].iter().find_map(|n| number(v,n).map(|x| (x,*n)));
        let mins = number(v,"windowDurationMins").or_else(||number(v,"window_minutes")).or_else(||number(v,"window_seconds").map(|x|x/60.0)).or_else(||number(v,"limit_window_seconds").map(|x|x/60.0)).or_else(||number(v,"window_hours").map(|x|x*60.0));
        if let (Some((u,n)),Some(m)) = (used,mins) {
            if u.is_finite() && u >= 0.0 && m.is_finite() && m > 0.0 {
                let percent = matches!(n,"used_percent"|"usedPercent"|"percent_used");
                let used = (if percent || u > 1.5 { u / 100.0 } else { u }).clamp(0.0,1.0);
                let reset = first_number(v,&["resets_in_seconds","reset_after_seconds"]).or_else(|| first_number(v,&["reset_at","resets_at","resets_at_seconds","resetsAt"]).map(|x|x-now as f64)).filter(|v|v.is_finite()).map(|x|x.max(0.0));
                found.push(Window {used,minutes:m,reset,limit:context});
            }
        }
        for (_, child) in m { collect(child,context,now,found); }
    } else if let Some(a) = v.as_array() { for child in a { collect(child,context,now,found); } }
}
fn find_string<'a>(v: &'a Node, name: &str) -> Option<&'a str> {
    if let Some(m) = v.as_object() { for (k,child) in m { if k.eq_ignore_ascii_case(name) { if let Some(s)=child.as_str() { return Some(s); } } if let Some(s)=find_string(child,name) {return Some(s)} } }
    if let Some(a) = v.as_array() { for child in a { if let Some(s)=find_string(child,name) {return Some(s)} } } None
}
pub fn parse(json_text: &str, now: DateTime<Utc>) -> Result<CodexUsage, ProviderError> {
    let v = codex_json::parse(json_text).map_err(|_| ProviderError("JSON 이 아닙니다.".into()))?;
    parse_node(&v, now)
}
fn parse_node(v: &Node, now: DateTime<Utc>) -> Result<CodexUsage, ProviderError> {
    let mut windows = Vec::new(); collect(v,None,now.timestamp(),&mut windows);
    if windows.is_empty() { return Err(ProviderError("사용률과 창 길이를 함께 가진 객체를 찾지 못했습니다.".into())); }
    let mut weekly: Option<&Window> = None; let mut session: Option<&Window> = None;
    for w in &windows { let pick = if w.minutes >= SESSION_WINDOW_MAX_MINUTES { &mut weekly } else { &mut session }; if pick.map_or(true,|p|w.minutes>p.minutes) { *pick=Some(w); } }
    let mut sorted: Vec<&Window> = windows.iter().collect(); sorted.sort_by(|a,b|b.minutes.total_cmp(&a.minutes));
    let summary = sorted.iter().map(|w| { let s = format!("{:.1}",w.used*100.0); format!("{:.0}m:{}%",w.minutes,s.strip_suffix(".0").unwrap_or(&s)) }).collect::<Vec<_>>().join(", ");
    Ok(CodexUsage {weekly_used:weekly.map(|x|x.used),session_used:session.map(|x|x.used),weekly_resets_in:weekly.and_then(|x|x.reset),session_resets_in:session.and_then(|x|x.reset),plan:find_string(v,"plan_type").or_else(||find_string(v,"planType")).or_else(||find_string(v,"plan")).unwrap_or("").to_owned(),limit_reached:weekly.and_then(|x|x.limit),windows_summary:summary})
}
impl CodexUsage {
    pub fn snapshot(&self, now: DateTime<Utc>, detail: &str) -> ProviderSnapshot {
        let window = |used: Option<f64>, reset: Option<f64>| used.map(|used| WindowUsage { used, resets_at: reset.and_then(|s| ChronoDuration::try_milliseconds((s*1000.0) as i64)).and_then(|d|now.checked_add_signed(d)) });
        let session_only = self.weekly_used.is_none() && self.session_used.is_some();
        let label = match self.plan.to_lowercase().as_str() {"free"=>"Free","plus"=>"Plus","pro"=>"Pro","prolite"=>"Pro Lite","team"=>"Team","enterprise"=>"Enterprise",_=>&self.plan};
        ProviderSnapshot { primary: if session_only {window(self.session_used,self.session_resets_in)} else {window(self.weekly_used,self.weekly_resets_in)}, secondary: if session_only {None} else {window(self.session_used,self.session_resets_in)}, plan:Some(label.into()),note:Some(if self.limit_reached == Some(true) {"한도 도달".into()} else {detail.into()}),history_key:Some(if session_only {"codex-session"} else {"codex"}.into()),primary_label:Some(if session_only {"세션"} else {"주간"}.into()),secondary_label:Some("세션".into()),captured_at:None }
    }
}
#[derive(PartialEq, Eq)]
pub struct Credential { token: String, account_id: String, pub auth_mode: String }
impl Credential {
    pub fn from_json(text: &str) -> Result<Option<Self>, ProviderError> {
        let v: Value = serde_json::from_str(text).map_err(|_|ProviderError("로그인 파일 형식이 올바르지 않습니다.".into()))?;
        let token=v.pointer("/tokens/access_token").and_then(Value::as_str).unwrap_or("");
        if token.trim().is_empty() { return Ok(None); }
        Ok(Some(Self { token:token.into(),account_id:v.pointer("/tokens/account_id").and_then(Value::as_str).unwrap_or("").into(),auth_mode:v.get("auth_mode").and_then(Value::as_str).unwrap_or("").into() }))
    }
    pub fn read(path: &Path) -> Result<Option<Self>, ProviderError> { match std::fs::read_to_string(path) { Ok(s) => Self::from_json(&s), Err(e) if e.kind()==std::io::ErrorKind::NotFound => Ok(None), Err(_) => Err(ProviderError("로그인 파일을 읽을 수 없습니다.".into())) } }
}
#[cfg(any(windows, test))]
fn decode_registered_home(value: &[u16]) -> Result<String, ProviderError> {
    String::from_utf16(value).map_err(|_| ProviderError("CODEX_HOME is not valid Unicode".into()))
}
/// Read the current user's and machine's persisted CODEX_HOME only if the process
/// environment has no value, matching the Windows C# fallback order.
#[cfg(windows)]
fn registered_home() -> Result<Option<String>, ProviderError> {
    use windows::{core::HSTRING, Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_NOEXPAND, RRF_RT_REG_SZ, RRF_RT_REG_EXPAND_SZ}};
    let flags=RRF_NOEXPAND | RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    for (key,subkey) in [(HKEY_CURRENT_USER,"Environment"),(HKEY_LOCAL_MACHINE,"SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment")] {
        let sub=HSTRING::from(subkey); let name=HSTRING::from("CODEX_HOME"); let mut bytes=0u32;
        // Registry size is capped before allocation; no credential files are read.
        let status=unsafe {RegGetValueW(key,&sub,&name,flags,None,None,Some(&mut bytes))};
        if status.0!=0 || bytes==0 || bytes>65536 {continue;}
        if bytes%2!=0 {return Err(ProviderError("CODEX_HOME is not valid Unicode".into()));}
        let mut buffer=vec![0u16;(bytes/2) as usize];
        let status=unsafe {RegGetValueW(key,&sub,&name,flags,None,Some(buffer.as_mut_ptr().cast()),Some(&mut bytes))};
        if status.0!=0 {continue;}
        if bytes%2!=0 {return Err(ProviderError("CODEX_HOME is not valid Unicode".into()));}
        let end=buffer.iter().position(|c|*c==0).unwrap_or(buffer.len());
        let value=decode_registered_home(&buffer[..end])?;
        if !value.trim().is_empty() {return Ok(Some(value));}
    }
    Ok(None)
}
#[cfg(not(windows))]
#[allow(clippy::unnecessary_wraps)] // Match the fallible Windows implementation.
fn registered_home() -> Result<Option<String>, ProviderError> {Ok(None)}
fn expand_variables(input:&str)->String {
    let mut out=String::new(); let mut rest=input;
    while let Some(start)=rest.find('%') {
        out.push_str(&rest[..start]); let suffix=&rest[start+1..];
        match suffix.find('%') {Some(end)=>{let name=&suffix[..end]; match std::env::var(name) {Ok(value)=>out.push_str(&value),Err(_)=>{out.push('%');out.push_str(name);out.push('%');}} rest=&suffix[end+1..];},None=>{out.push_str(&rest[start..]);return out;}}
    }
    out.push_str(rest); out
}
/// Resolve CODEX_HOME at each call, including Windows user/machine fallback.
pub fn auth_path() -> Result<PathBuf, ProviderError> {
    let home = std::env::var_os(if cfg!(windows) {"USERPROFILE"} else {"HOME"}).ok_or_else(||ProviderError("프로필 경로를 찾을 수 없습니다.".into()))?;
    let home = PathBuf::from(home);
    let custom = match std::env::var("CODEX_HOME") {
        Ok(value) if !value.trim().is_empty() => Some(value),
        Ok(_) | Err(std::env::VarError::NotPresent) => registered_home()?,
        // Do not log or reinterpret the configured path, or fall back to another account.
        Err(std::env::VarError::NotUnicode(_)) => return Err(ProviderError("CODEX_HOME is not valid Unicode".into())),
    };
    let dir = match custom { None => home.join(".codex"), Some(s) => {let s=expand_variables(s.trim()); let p=if s.starts_with("~/") || s.starts_with("~\\") {home.join(&s[2..])} else {PathBuf::from(s)}; if p.is_absolute() {p} else {home.join(p)}} };
    Ok(dir.join("auth.json"))
}
pub fn parse_raw(text: &str, endpoint: &str, now: DateTime<Utc>) -> FetchResult { match parse(text,now) { Ok(u)=>FetchResult {status:FetchStatus::Ok,usage:Some(u),detail:endpoint.into(),endpoint:endpoint.into(),raw_json:Some(text.into())}, Err(e)=>FetchResult {status:FetchStatus::SchemaChanged,usage:None,detail:e.0,endpoint:endpoint.into(),raw_json:Some(text.into())} } }
pub fn fetch_http<T: Transport>(http: &T, host: &str, path: &Path, now: DateTime<Utc>) -> FetchResult {
    if http::validate_base(host,DEFAULT_HOST).is_err() { return FetchResult::fail(FetchStatus::NoCredential,"Codex 진단 URL은 루프백만 허용합니다."); }
    let c = match Credential::read(path) {Ok(Some(c))=>c,Ok(None)=>return FetchResult::fail(FetchStatus::NoCredential,"Codex ChatGPT 플랜 토큰을 찾지 못했습니다."),Err(e)=>return FetchResult::fail(FetchStatus::NoCredential,e.0)};
    fetch_http_with_credential(http, host, &c, now)
}

pub fn fetch_http_with_credential<T: Transport + ?Sized>(http: &T, host: &str, c: &Credential, now: DateTime<Utc>) -> FetchResult {
    if http::validate_base(host,DEFAULT_HOST).is_err() { return FetchResult::fail(FetchStatus::NoCredential,"Invalid Codex host"); }
    let mut auth = None; let mut network = None; let mut schema = None;
    let mut last = String::from("알려진 경로에서 응답을 받지 못했습니다.");
    for p in CANDIDATE_PATHS { let url=format!("{}{p}",host.trim_end_matches('/')); let response=http.get(Request {url:&url,bearer:&c.token,user_agent:Some("codex_cli_rs/0.44.0 (Windows 10; x86_64)"),originator:Some("codex_cli_rs"),account_id:Some(&c.account_id),timeout:Duration::from_secs(10)});
        let r=match response {Ok(r)=>r,Err(_)=>{network.get_or_insert_with(|| {let mut x=FetchResult::fail(FetchStatus::NetworkError,format!("{p} → 네트워크 오류"));x.endpoint=url.clone();x});continue}};
        match r.status {
            401 | 403 | 429 => {
                auth.get_or_insert_with(|| {
                    let status = if r.status == 429 { FetchStatus::RateLimited } else { FetchStatus::Expired };
                    let mut result = FetchResult::fail(status, format!("{p} → {}", r.status));
                    result.endpoint = url;
                    result
                });
            }
            200..=299 => {
                // A route can return the web app's HTML with HTTP 200 instead of quota data.
                let mut result = parse_raw(&r.body, &url, now);
                if result.ok() {
                    result.detail = format!("{p} → {}", r.status);
                    return result;
                }
                result.detail = format!("{p} → {} 이지만 해석하지 못했습니다: {}", r.status, result.detail);
                schema = Some(result);
            }
            code => last = format!("{p} → {code}"),
        }
    }
    auth.or(network).or(schema).unwrap_or_else(||FetchResult::fail(FetchStatus::SchemaChanged,last))
}
/// Choose Codex quota only, never a different product bucket.
pub fn select_bucket(result: &Value) -> Result<&Value, ProviderError> {
    if let Some(map)=result.get("rateLimitsByLimitId").and_then(Value::as_object) {if let Some(v)=map.get("codex") {return Ok(v)} if !map.is_empty(){return Err(ProviderError("Codex bucket missing".into()))}}
    if let Some(v)=result.get("rateLimits").filter(|v|v.is_object()) {if v.get("limitId").and_then(Value::as_str).map_or(false,|x|x!="codex") {return Err(ProviderError("Different quota bucket".into()))}return Ok(v)}
    Err(ProviderError("Rate limits missing".into()))
}

// Select with the same last-property semantics as select_bucket, without
// collapsing duplicates inside the selected subtree or interpreting sentinel keys.
fn select_bucket_node(result: &Node) -> Result<&Node, ProviderError> {
    if let Some(map) = result.get("rateLimitsByLimitId").and_then(Node::as_object) {
        if let Some(v) = result.get("rateLimitsByLimitId").and_then(|v| v.get("codex")) { return Ok(v); }
        if !map.is_empty() { return Err(ProviderError("Codex bucket missing".into())); }
    }
    if let Some(v) = result.get("rateLimits").filter(|v| v.as_object().is_some()) {
        if v.get("limitId").and_then(Node::as_str).is_some_and(|x| x != "codex") {
            return Err(ProviderError("Different quota bucket".into()));
        }
        return Ok(v);
    }
    Err(ProviderError("Rate limits missing".into()))
}
/// Discover bundled and PATH native CLI, skipping WindowsApps aliases.
pub fn find_executable() -> Option<PathBuf> {
    let mut roots=Vec::new(); if let Some(x)=std::env::var_os("LOCALAPPDATA") {roots.push(PathBuf::from(x));} if let Some(x)=std::env::var_os("USERPROFILE") {roots.push(PathBuf::from(x).join("AppData/Local"));}
    for root in roots {let dir=root.join("OpenAI/Codex/bin"); if let Ok(entries)=std::fs::read_dir(dir) {let mut found: Vec<_>=entries.flatten().map(|e|e.path().join("codex.exe")).filter(|p|p.is_file()).collect();found.sort_by_key(|p|std::fs::metadata(p).and_then(|m|m.modified()).ok());if let Some(p)=found.pop(){return Some(p)}}}
    for p in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {if p.to_string_lossy().to_ascii_lowercase().trim_end_matches(['\\','/']).ends_with("microsoft\\windowsapps") {continue;} let file=p.join(if cfg!(windows){"codex.exe"}else{"codex"});if file.is_file(){return Some(file)}} None
}
// Reject a frame before it grows without bound. The queue is also bounded;
// on overflow the reader closes stdout instead of blocking on a channel send.
// This does not make pipe I/O cancellable.
const MAX_RPC_LINE: usize = 4 * 1024 * 1024;
const MAX_QUEUED_RPC_LINES: usize = 8;
#[derive(Debug, PartialEq, Eq)]
enum FrameError { Read, TooLarge }

fn read_rpc_line(reader: &mut impl BufRead) -> Result<Option<String>, FrameError> {
    let mut bytes = Vec::new();
    // Two extra bytes accommodate CRLF. Stop even if the peer never sends LF.
    (&mut *reader).take((MAX_RPC_LINE + 2) as u64)
        .read_until(b'\n', &mut bytes).map_err(|_| FrameError::Read)?;
    if bytes.is_empty() { return Ok(None); }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') { bytes.pop(); }
    }
    if bytes.len() > MAX_RPC_LINE { return Err(FrameError::TooLarge); }
    String::from_utf8(bytes).map(Some).map_err(|_| FrameError::Read)
}

fn forward_rpc_lines(mut reader: impl BufRead, tx: mpsc::SyncSender<Result<String, FrameError>>) {
    loop {
        match read_rpc_line(&mut reader) {
            Ok(Some(line)) => if tx.try_send(Ok(line)).is_err() { break; },
            Ok(None) => break,
            Err(error) => { let _ = tx.try_send(Err(error)); break; }
        }
    }
}

/// Run line-oriented JSON-RPC with a nominal 20-second receive deadline. The caller may
/// pass a synthetic executable; no stdout/stderr is printed or included in errors.
pub fn fetch_app_server(exe: &Path, codex_home: &Path, now: DateTime<Utc>) -> FetchResult {
    fetch_app_server_inner(exe, codex_home, now, None)
}

/// Identity is returned separately so quota results never expose account identifiers.
pub fn fetch_app_server_bound(exe: &Path, codex_home: &Path, now: DateTime<Utc>) -> (FetchResult, Option<String>) {
    let mut identity = None;
    let result = fetch_app_server_inner(exe, codex_home, now, Some(&mut identity));
    (result, identity)
}

fn app_server_account_identity(account: &Node) -> Option<String> {
    if account.get("type")?.as_str()? != "chatgpt" { return None; }
    let email = account.get("email")?.as_str()?.trim();
    if email.is_empty() || email.len() > 320 { return None; }
    let plan = account.get("planType").and_then(Node::as_str).unwrap_or("");
    if plan.len() > 64 { return None; }
    Some(format!("{email}\0{plan}"))
}

fn fetch_app_server_inner(exe: &Path, codex_home: &Path, now: DateTime<Utc>, identity: Option<&mut Option<String>>) -> FetchResult {
    let mut command=Command::new(exe); command.arg("app-server").env("CODEX_HOME",codex_home).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)] {use std::os::windows::process::CommandExt; command.creation_flags(0x08000000);}
    let mut child=match command.spawn(){Ok(p)=>p,Err(_)=>return FetchResult::fail(FetchStatus::NoCredential,"설치된 Codex 클라이언트를 실행할 수 없습니다.")};
    let mut input=child.stdin.take().unwrap(); let output=child.stdout.take().unwrap(); let (tx,rx)=mpsc::sync_channel(MAX_QUEUED_RPC_LINES);
    std::thread::spawn(move || forward_rpc_lines(BufReader::new(output), tx));
    let deadline=Instant::now()+Duration::from_secs(20);
    let call = (|| -> Result<FetchResult, ProviderError> {
        fn send(input: &mut impl Write,v: Value)->Result<(),ProviderError>{writeln!(input,"{v}").and_then(|_|input.flush()).map_err(|_|ProviderError("Codex RPC write failed".into()))}
        fn reply(rx: &mpsc::Receiver<Result<String, FrameError>>, id: i64, deadline: Instant) -> Result<Node, ProviderError> {
            loop {
                let remaining = deadline.checked_duration_since(Instant::now()).ok_or_else(|| ProviderError("Codex RPC timeout".into()))?;
                let line = rx.recv_timeout(remaining).map_err(|e| ProviderError(match e {
                    mpsc::RecvTimeoutError::Timeout => "Codex RPC timeout",
                    mpsc::RecvTimeoutError::Disconnected => "Codex RPC ended",
                }.into()))?.map_err(|e| ProviderError(match e {
                    FrameError::Read => "Codex RPC read failed",
                    FrameError::TooLarge => "Codex RPC reply too large",
                }.into()))?;
                let v = codex_json::parse(&line).map_err(|_| ProviderError("Codex RPC invalid JSON".into()))?;
                if v.get("id").and_then(Node::as_i64) != Some(id) { continue; }
                if v.get("error").is_some() { return Err(ProviderError("Codex RPC rejected".into())); }
                if v.get("result").is_none() { return Err(ProviderError("Codex RPC result missing".into())); }
                return Ok(v);
            }
        }
        send(&mut input,json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"quotra","title":"Quotra","version":env!("CARGO_PKG_VERSION")}}}))?; reply(&rx,1,deadline)?;
        send(&mut input,json!({"method":"initialized","params":{}}))?;
        send(&mut input,json!({"id":2,"method":"account/read","params":{"refreshToken":false}}))?; let account_reply=reply(&rx,2,deadline)?; let account=account_reply.get("result").and_then(|r| r.get("account")).filter(|a|!a.is_null()).ok_or_else(||ProviderError("Codex 클라이언트에 저장된 로그인이 없습니다.".into()))?;
        // C# rejects non-object accounts and non-string/non-null types before quota lookup.
        if account.as_object().is_none() || account.get("type").is_some_and(|t| !t.is_null() && t.as_str().is_none()) {return Err(ProviderError("Codex RPC invalid account".into()))}
        if account.get("type").and_then(Node::as_str)==Some("apiKey"){return Err(ProviderError("Codex가 API 키로 로그인되어 있습니다.".into()))}
        send(&mut input,json!({"id":3,"method":"account/rateLimits/read"}))?;let quota_reply=reply(&rx,3,deadline)?;let result=quota_reply.get("result").expect("reply validates result");let bucket=select_bucket_node(result)?;let mut usage=parse_node(bucket,now).map_err(|_|ProviderError("Codex가 숫자로 된 사용 한도를 반환하지 않았습니다.".into()))?;if let Some(p)=account.get("planType").and_then(Node::as_str){usage.plan=p.into()}
        if let Some(identity) = identity {
            if let Some(before) = app_server_account_identity(account) {
                send(&mut input,json!({"id":4,"method":"account/read","params":{"refreshToken":false}}))?;
                let after = reply(&rx,4,deadline)?;
                let after = after.get("result").and_then(|r| r.get("account")).and_then(app_server_account_identity);
                if after.as_ref() != Some(&before) {
                    return Err(ProviderError("Codex account changed during quota lookup".into()));
                }
                *identity = Some(before);
            }
        }

        Ok(FetchResult {status:FetchStatus::Ok,usage:Some(usage),detail:"Codex 클라이언트 로그인으로 조회".into(),endpoint:"codex:account/rateLimits/read".into(),raw_json:None})
    })();
    drop(rx); // A later frame handoff fails; this cannot interrupt a blocked OS read.
    let _=child.kill();let _=child.wait();
    match call {Ok(r)=>r,Err(e)=>FetchResult::fail(if e.0.contains("timeout"){FetchStatus::NetworkError}else if e.0=="Codex가 숫자로 된 사용 한도를 반환하지 않았습니다." {FetchStatus::SchemaChanged}else{FetchStatus::NoCredential},e.0)}
}
/// Default behavior tries the local app server before read-only auth.json HTTP.
pub fn fetch<T: Transport>(http: &T, host: &str, auth_override: Option<&Path>, now: DateTime<Utc>) -> FetchResult {
    let path=match auth_override {Some(p)=>p.to_path_buf(),None=>match auth_path(){Ok(p)=>p,Err(e)=>return FetchResult::fail(FetchStatus::NoCredential,e.0)}};
    let first=if auth_override.is_none() && host.eq_ignore_ascii_case(DEFAULT_HOST) {Some(match find_executable(){Some(exe)=>fetch_app_server(&exe,path.parent().unwrap_or(Path::new(".")),now),None=>FetchResult::fail(FetchStatus::NoCredential,"설치된 Codex 조회 클라이언트를 찾지 못했습니다.")})}else{None};
    if let Some(ref r)=first {if r.ok(){return first.unwrap()}}
    let mut r=fetch_http(http,host,&path,now); if !r.ok(){if let Some(f)=first {r.detail=format!("{} {}",f.detail,r.detail)}} r
}

#[cfg(test)]
mod rpc_frame_tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn registry_home_utf16_rejects_invalid_without_disclosing_it() {
        let valid: Vec<u16> = "custom-한".encode_utf16().collect();
        assert_eq!(decode_registered_home(&valid).unwrap(), "custom-한");
        assert_eq!(decode_registered_home(&[]).unwrap(), "");
        for invalid in [&[0xd800][..], &[0xdc00][..]] {
            assert_eq!(decode_registered_home(invalid).unwrap_err().to_string(), "CODEX_HOME is not valid Unicode");
        }
    }

    #[test]
    fn bucket_selection_obeys_last_property_and_product_guard() {
        let cases = [
            (r#"{"result":{"rateLimitsByLimitId":{},"rateLimits":{"limitId":"codex","used":0.2}}}"#, Some(Some(0.2))),
            (r#"{"result":{"rateLimitsByLimitId":{"codex":null},"rateLimits":{"used":0.2}}}"#, Some(None)),
            (r#"{"result":{"rateLimitsByLimitId":{"codex":{"used":0.1},"\u0063odex":{"used":0.2,"used":0.3}}}}"#, Some(Some(0.3))),
            (r#"{"result":{"rateLimitsByLimitId":{"other":{}},"rateLimits":{"used":0.2}}}"#, None),
            (r#"{"result":{"rateLimits":{"limitId":"codex","limitId":"other","used":0.2}}}"#, None),
        ];
        for (line, expected) in cases {
            let root = codex_json::parse(line).unwrap();
            let actual = select_bucket_node(root.get("result").unwrap());
            match expected {
                Some(value) => assert_eq!(actual.unwrap().get("used").and_then(Node::as_f64), value),
                None => assert!(actual.is_err(), "{line}"),
            }
            let reference: Value = serde_json::from_str(line).unwrap();
            assert_eq!(select_bucket(&reference["result"]).is_ok(), expected.is_some(), "{line}");
        }
    }

    #[test]
    fn line_bounds_crlf_eof_and_utf8() {
        let mut exact = vec![b'x'; MAX_RPC_LINE];
        exact.extend_from_slice(b"\r\nnext\n");
        let mut r = BufReader::with_capacity(17, Cursor::new(exact));
        assert_eq!(read_rpc_line(&mut r).unwrap().unwrap().len(), MAX_RPC_LINE);
        assert_eq!(read_rpc_line(&mut r).unwrap().as_deref(), Some("next"));
        assert_eq!(read_rpc_line(&mut r).unwrap(), None);

        let mut r = Cursor::new(vec![b'x'; MAX_RPC_LINE]);
        assert_eq!(read_rpc_line(&mut r).unwrap().unwrap().len(), MAX_RPC_LINE);
        let mut r = Cursor::new(vec![b'x'; MAX_RPC_LINE + 1]);
        assert_eq!(read_rpc_line(&mut r), Err(FrameError::TooLarge));
        let mut over = vec![b'x'; MAX_RPC_LINE + 1];
        over.extend_from_slice(b"\r\n");
        assert_eq!(read_rpc_line(&mut Cursor::new(over)), Err(FrameError::TooLarge));
        assert_eq!(read_rpc_line(&mut Cursor::new(b"\xff\n")), Err(FrameError::Read));
        assert_eq!(read_rpc_line(&mut Cursor::new(b"end\r")).unwrap().as_deref(), Some("end\r"));
        assert_eq!(read_rpc_line(&mut BufReader::with_capacity(1, Cursor::new("é\r\n"))).unwrap().as_deref(), Some("é"));
    }

    #[test]
    fn full_queue_closes_without_blocking_the_reader() {
        let (tx, rx) = mpsc::sync_channel(MAX_QUEUED_RPC_LINES);
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let bytes = b"{}\n".repeat(MAX_QUEUED_RPC_LINES + 1);
            forward_rpc_lines(BufReader::new(Cursor::new(bytes)), tx);
            let _ = done_tx.send(());
        });
        let finished = done_rx.recv_timeout(Duration::from_secs(5)).is_ok();
        if !finished { drop(rx); worker.join().unwrap(); panic!("reader blocked on a full queue"); }
        worker.join().unwrap();
        let frames: Vec<_> = rx.iter().collect();
        assert_eq!(frames.len(), MAX_QUEUED_RPC_LINES);
        assert!(frames.iter().all(|frame| frame.as_deref() == Ok("{}")));
    }
}

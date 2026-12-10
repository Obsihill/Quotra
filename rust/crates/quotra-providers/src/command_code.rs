//! Command Code identity, billing and subscription protocol.
use crate::{auth::{CredentialStore, COMMAND_CODE_RESOURCE}, http::{self,Request,Transport}, ProviderError,ProviderSnapshot,WindowUsage};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest,Sha256};
use std::time::Duration;
pub const DEFAULT_BASE: &str = "https://api.commandcode.ai";
const SCHEMA: &str = "Command Code 사용량 응답 형식이 바뀌어 값을 읽지 못했습니다.";
pub fn normalize_key(key:&str)->Result<&str,ProviderError>{let trimmed=key.trim();if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) || key.chars().any(char::is_control){Err(ProviderError("올바른 Command Code API 키를 입력하세요.".into()))}else{Ok(trimmed)}}
fn unwrap_data(v:&Value)->&Value{v.get("data").filter(|v|v.is_object()).unwrap_or(v)}
pub fn plan_info(id: Option<&str>)->Option<(&'static str,f64)> {
    let id=id.unwrap_or("").to_lowercase().replace('_',"-");
    let plans=[("individual-pro-v1","Pro",80.0),("individual-go-v1","Go",10.0),("individual-provider","Provider",15.0),("individual-goat","GOAT",70.0),("individual-ultra","Ultra",300.0),("individual-max","Max",150.0),("individual-pro","Pro",30.0),("individual-go","Go",10.0),("teams-pro","Teams Pro",40.0)];
    plans.into_iter().find_map(|(prefix,name,cap)|if id==prefix || id.strip_prefix(prefix).map_or(false,|s|s.starts_with('-')) {Some((name,cap))} else {None})
}
fn reset(v:&Value)->Option<DateTime<Utc>> {
    if let Some(n)=v.as_i64().filter(|n|*n>0) {
        // DateTimeOffset ends at 9999-12-31; chrono also permits later years.
        return if n<1_000_000_000_000 {
            (n<=253_402_300_799).then(||DateTime::from_timestamp(n,0)).flatten()
        } else {
            (n<=253_402_300_799_999).then(||DateTime::from_timestamp_millis(n)).flatten()
        };
    }
    let s=v.as_str()?; DateTime::parse_from_rfc3339(s).ok().map(|x|x.with_timezone(&Utc)).or_else(||chrono::NaiveDateTime::parse_from_str(s,"%Y-%m-%d %H:%M:%S").ok().map(|t|t.and_utc()))
}
fn read_window(v:&Value,name:&str)->Result<Option<WindowUsage>,ProviderError>{
    let w=match v.get(name){None|Some(Value::Null)=>return Ok(None),Some(w)=>w};
    let used=w.get("used").and_then(Value::as_f64).filter(|n|n.is_finite()).ok_or_else(||ProviderError(SCHEMA.into()))?;
    let cap=w.get("cap").and_then(Value::as_f64).filter(|n|n.is_finite()).ok_or_else(||ProviderError(SCHEMA.into()))?;
    if cap<=0.0 {return Ok(None)} Ok(Some(WindowUsage{used:(used/cap).clamp(0.0,1.0),resets_at:w.get("resetAt").and_then(reset)}))
}
pub fn parse_usage(credits:&Value,subscription:&Value,account_hash:&str)->Result<ProviderSnapshot,ProviderError>{
    let payload=unwrap_data(credits);let sub=unwrap_data(subscription);if !payload.is_object()||!sub.is_object(){return Err(ProviderError(SCHEMA.into()))}
    let limits=payload.get("windowLimits").filter(|v|v.is_object());let five=match limits{Some(v)=>read_window(v,"fiveHour")?,None=>None};let weekly=match limits{Some(v)=>read_window(v,"weekly")?,None=>None};
    let remaining=payload.pointer("/credits/monthlyCredits").and_then(Value::as_f64).filter(|n|n.is_finite()&&*n>=0.0).ok_or_else(||ProviderError(SCHEMA.into()))?;
    let plan_id=sub.get("planId").and_then(Value::as_str); let plan=plan_info(plan_id);
    let monthly=match plan {Some((_,cap)) if sub.get("status").and_then(Value::as_str)==Some("active") && remaining<=cap =>Some(WindowUsage{used:(1.0-remaining/cap).clamp(0.0,1.0),resets_at:sub.get("currentPeriodEnd").and_then(reset)}),_=>None};
    let amount=|n:f64| {let s=format!("{n:.2}");s.trim_end_matches('0').trim_end_matches('.').to_owned()};
    let mut note=if let (Some(_),Some((_,cap)))=(&monthly,plan){format!("월간 크레딧 {}/{} 남음 · 총량은 공식 CLI 플랜 기준",amount(remaining),amount(cap))}else{format!("월간 크레딧 {} 남음 · 월간 총량을 확인할 수 없어 사용률을 표시하지 않습니다",amount(remaining))};
    if let Some(w)=weekly{note.push_str(&format!(" · 별도 주간 제한 {:.0}% 사용",w.used*100.0))}
    Ok(ProviderSnapshot{primary:monthly,secondary:five,plan:plan.map(|p|p.0.into()),note:Some(note),history_key:Some(format!("commandcode-monthly-{account_hash}-{}",plan_id.unwrap_or(""))),primary_label:Some("월간".into()),secondary_label:Some("5시간".into()),captured_at:None})
}
fn percent_encode(s:&str)->String {let mut out=String::new();for b in s.bytes(){if b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_'|b'.'|b'~'){out.push(b as char)}else{out.push_str(&format!("%{b:02X}"))}}out}
fn get<T:Transport>(http:&T,base:&str,path:&str,key:&str)->Result<Value,ProviderError>{
    let url=format!("{}{path}",base.trim_end_matches('/'));let r=http.get(Request{url:&url,bearer:key,user_agent:Some("cli"),originator:None,account_id:None,timeout:Duration::from_secs(10)}).map_err(|_|ProviderError("Command Code 네트워크 조회 실패".into()))?;
    match r.status {401=>return Err(ProviderError("Command Code API 키가 유효하지 않거나 만료되었습니다. 프로바이더 설정에서 새 API 키를 연결하세요.".into())),403=>return Err(ProviderError("Command Code 사용량 조회가 거부되었습니다. 계정 또는 조직 접근 권한을 확인하세요.".into())),429=>return Err(ProviderError("Command Code 사용량 조회가 일시적으로 제한되었습니다. 다음 자동 갱신 때 다시 시도합니다.".into())),200..=299=>{},n=>return Err(ProviderError(format!("Command Code 사용량 조회에 실패했습니다(HTTP {n}).")))}
    serde_json::from_str(&r.body).map_err(|_|ProviderError(SCHEMA.into()))
}
/// Verification always uses this explicitly supplied key, without touching storage.
pub fn fetch_with_key<T:Transport>(http:&T,base:&str,key:&str)->Result<ProviderSnapshot,ProviderError>{
    let key=normalize_key(key)?; http::validate_base(base,DEFAULT_BASE)?;
    let identity=get(http,base,"/alpha/whoami?limits=1",key)?;let account=unwrap_data(&identity);let org=account.pointer("/org/id").and_then(Value::as_str);let query=org.filter(|s|!s.trim().is_empty()).map(|s|format!("?orgId={}",percent_encode(s))).unwrap_or_default();
    let credits=get(http,base,&format!("/alpha/billing/credits{query}"),key)?;let sub=get(http,base,&format!("/alpha/billing/subscriptions{query}"),key)?;
    let id=org.or_else(||account.pointer("/user/id").and_then(Value::as_str)).unwrap_or(key);let hash=format!("{:X}",Sha256::digest(id.as_bytes()));parse_usage(&credits,&sub,&hash[..16])
}
pub fn fetch_saved<T:Transport,S:CredentialStore>(http:&T,store:&S,base:&str)->Result<ProviderSnapshot,ProviderError>{let key=store.load(COMMAND_CODE_RESOURCE)?;match key.as_deref().filter(|s|!s.trim().is_empty()){Some(k)=>fetch_with_key(http,base,k),None=>Ok(ProviderSnapshot::default())}}

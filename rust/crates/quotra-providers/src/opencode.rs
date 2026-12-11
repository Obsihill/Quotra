//! OpenCode Go: monthly usage only; seconds/milliseconds reset parsing.
use crate::{auth::{CredentialStore,OPENCODE_RESOURCE}, http::{Request,Transport}, ProviderError,ProviderSnapshot,WindowUsage};
use chrono::{DateTime,Utc};
use serde_json::Value;
use std::time::Duration;
pub const USAGE_URL:&str="https://opencode.ai/zen/go/v1/usage";
const SCHEMA:&str="OpenCode Go 사용량 응답 형식을 확인할 수 없습니다.";
pub fn parse_window(usage:&Value,name:&str)->Result<Option<WindowUsage>,ProviderError>{
    let row=match usage.get(name).filter(|v|v.is_object()){Some(v)=>v,None=>return Ok(None)};
    let percent=match row.get("percent").and_then(Value::as_f64).filter(|n|n.is_finite()){Some(n)=>n,None=>return Ok(None)};
    let reset=match row.get("resetsAt").and_then(Value::as_f64).filter(|n|n.is_finite()&&*n>0.0){None=>None,Some(epoch)=>{
        let ms=if epoch>1e10{epoch}else{epoch*1000.0};
        if ms > i64::MAX as f64 {return Err(ProviderError(SCHEMA.into()))}
        // DateTimeOffset.FromUnixTimeMilliseconds rejects dates after year 9999.
        // Check after truncation, just as the C# checked long conversion does.
        let millis=ms as i64;
        if millis > 253_402_300_799_999 {return Err(ProviderError(SCHEMA.into()))}
        Some(DateTime::<Utc>::from_timestamp_millis(millis).ok_or_else(||ProviderError(SCHEMA.into()))?)
    }};
    Ok(Some(WindowUsage{used:(percent/100.0).clamp(0.0,1.0),resets_at:reset}))
}
pub fn parse_usage(json:&str)->Result<ProviderSnapshot,ProviderError>{
    let v:Value=serde_json::from_str(json).map_err(|_|ProviderError(SCHEMA.into()))?;let usage=v.get("usage").ok_or_else(||ProviderError(SCHEMA.into()))?;
    let monthly=parse_window(usage,"monthly")?.ok_or_else(||ProviderError("월간 사용량을 확인할 수 없습니다.".into()))?;
    let remaining=(1.0-monthly.used)*100.0;let percent=format!("{remaining:.1}");
    Ok(ProviderSnapshot{note:Some(format!("월간 잔여 {}%",percent.strip_suffix(".0").unwrap_or(&percent))),primary:Some(monthly),plan:Some("OpenCode Go".into()),history_key:Some("opencode-go-monthly".into()),..Default::default()})
}
pub fn fetch_with_key<T:Transport + ?Sized>(http:&T,key:&str)->Result<ProviderSnapshot,ProviderError>{
    let r=http.get(Request{url:USAGE_URL,bearer:key.trim(),user_agent:None,originator:None,account_id:None,timeout:Duration::from_secs(8)}).map_err(|_|ProviderError("OpenCode Go 네트워크 조회 실패".into()))?;
    match r.status{200..=299=>parse_usage(&r.body),401|403=>Err(ProviderError("API 키가 유효하지 않거나 사용량 조회 권한이 없습니다.".into())),s=>Err(ProviderError(format!("OpenCode Go 조회 실패 (HTTP {s}). 잠시 후 다시 시도하세요.")))}
}
pub fn fetch_saved<T:Transport,S:CredentialStore>(http:&T,store:&S)->Result<ProviderSnapshot,ProviderError>{let key=store.load(OPENCODE_RESOURCE)?;match key.as_deref().filter(|s|!s.trim().is_empty()){Some(k)=>fetch_with_key(http,k),None=>Ok(ProviderSnapshot::default())}}

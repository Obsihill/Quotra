use chrono::{TimeZone,Utc,Duration};
use quotra_app_core::{parse_catalog,ProviderState,CatalogEntry,sample};
use quotra_core::{UsageHistory,UsageWindow};
use quotra_providers::{ProviderSnapshot,WindowUsage};

fn time() -> chrono::DateTime<Utc> { Utc.with_ymd_and_hms(2026,1,1,0,0,0).unwrap() }
fn state() -> ProviderState { ProviderState::new(CatalogEntry { id:"example".into(), plan:"base".into(),note:"note".into(), ..Default::default() }, true) }
fn snapshot(v: f64) -> ProviderSnapshot { ProviderSnapshot { primary:Some(WindowUsage {used:v,resets_at:None}),history_key:Some("scope-1".into()), ..Default::default() } }

#[test]
fn catalog_comments_keep_urls_quotes_and_enabled_defaults() {
 let c=parse_catalog(r#"// before
 [{"id":"x", "note":"https://foo/a//b", "plan":"escaped \"/*\""}, /* multiline
 comment */ {"id":"y","enabled":false}]"#).unwrap();
 assert_eq!(c.len(),2); assert!(c[0].enabled); assert!(!c[1].enabled);
 assert_eq!(c[0].note,"https://foo/a//b"); assert_eq!(c[0].plan,"escaped \"/*\"");
 assert!(parse_catalog("[] /* unclosed").is_err());
 assert!(parse_catalog("[{\"enabled\":tr/*c*/ue}]").is_err());
}
#[test]
fn apply_clamps_values_preserves_null_and_falls_back_to_catalog() {
 let mut p=state(); let mut s=snapshot(1.5); s.plan=Some("  ".into()); s.primary_label=Some("월간".into());
 assert!(p.apply(0,s,time())); assert_eq!(p.primary.as_ref().unwrap().used,1.0); assert!(p.secondary.is_none());
 assert_eq!(p.plan,"base"); assert_eq!(p.note,"note"); assert_eq!(p.primary_label,"월간"); assert_eq!(p.status_text(),"연결됨");
}
#[test]
fn credential_revision_blocks_stale_success_and_failure() {
 let mut p=state(); let old=p.revision(); p.clear_values();
 assert!(!p.apply(old,snapshot(0.9),time())); assert!(!p.fail(old,"stale".into(),false));
 assert!(p.primary.is_none() && p.error.is_none()); assert!(p.apply(p.revision(),snapshot(0.3),time()));
}
#[test]
fn network_failure_keeps_last_but_disconnection_clears() {
 let mut p=state(); p.apply(0,snapshot(0.4),time());
 p.fail(0,"timeout".into(),false); assert_eq!(p.primary.as_ref().unwrap().used,0.4); assert_eq!(p.status_text(),"조회 오류");
 p.fail(0,"no login".into(),true); assert!(p.primary.is_none() && p.updated_at.is_none() && p.history_key.is_none());
 assert_eq!(p.status_text(),"등록 안 됨"); assert_eq!(p.note,"no login");
}
#[test]
fn sampling_uses_observation_time_and_never_samples_failed_refreshes() {
 let h=UsageHistory::new(); let mut a=state(); let mut b=state();
 let captured=time()-Duration::minutes(3); let mut s=snapshot(0.4); s.captured_at=Some(captured);
 a.apply(0,s,time()); b.apply(0,snapshot(0.7),time()); b.fail(0,"network".into(),false);
 assert!(sample(&h,&[a.clone(),b],time()));
 assert_eq!(h.total_samples(),1); assert_eq!(h.points("scope-1",UsageWindow::Primary)[0].at,captured.fixed_offset());
 assert!(sample(&h,&[a],time()+Duration::minutes(2))); assert_eq!(h.total_samples(),1);
}
#[test]
fn sampling_without_a_value_never_fabricates_zero() {
 let h=UsageHistory::new(); assert!(!sample(&h,&[state()],time())); assert_eq!(h.total_samples(),0);
}

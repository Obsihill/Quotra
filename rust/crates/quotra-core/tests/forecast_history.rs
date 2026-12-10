use chrono::{DateTime, Duration, FixedOffset, TimeZone};
use quotra_core::*;
use std::{fs, path::PathBuf, sync::atomic::{AtomicUsize, Ordering}};

fn now() -> DateTime<FixedOffset> { FixedOffset::east_opt(0).unwrap().with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() }
fn point(minutes: i64, used: f64) -> UsagePoint { UsagePoint { at: now() + Duration::minutes(minutes), used } }
fn series<F: Fn(f64) -> f64>(from: i64, to: i64, step: i64, f: F) -> Vec<UsagePoint> {
    (from..=to).step_by(step as usize).map(|m| point(m, f(m as f64 / 60.0))).collect()
}
fn run(points: &[UsagePoint], used: f64) -> ForecastResult { compute(points, used, now(), None, None) }
fn near(actual: f64, expected: f64, tolerance: f64) { assert!((actual - expected).abs() <= tolerance, "{actual} != {expected}"); }
fn hours(d: Duration) -> f64 { d.num_milliseconds() as f64 / 3_600_000.0 }

// Original ForecastSelfTest scenarios, with its tolerances and status assertions.
#[test]
fn steady_and_idle() {
    let r = run(&series(-180, 0, 10, |h| 0.10 + 0.10*h), 0.40);
    assert_eq!(r.status, ForecastStatus::Depleting); near(r.rate_per_hour, 0.10, 0.002); near(hours(r.time_left.unwrap()), 6.0, 0.1);
    let r = run(&series(-180, 0, 10, |_| 0.30), 0.30);
    assert_eq!(r.status, ForecastStatus::Idle);
    assert_eq!(forecast_detail(&r, now()), "소모 없음 (표본 19개, 3시간 0분)");
}
#[test]
fn reset_drop_and_strict_threshold() {
    let mut s = series(-180, -130, 10, |h| 0.10 + 0.80*(h+3.0));
    s.push(point(-120, 0.10));
    s.extend(series(-110, 0, 10, |h| 0.10 + 0.06*(h+2.0)));
    s.reverse();
    let r = run(&s, 0.22);
    assert_eq!(r.status, ForecastStatus::Depleting); near(r.rate_per_hour, 0.06, 0.002); near(hours(r.time_left.unwrap()), 13.0, 0.3);
    assert_eq!(r.sample_count, 13);
    // Equality at the threshold is not a reset (use exactly representable fractions).
    let o = ForecastOptions { reset_drop_threshold: 0.125, ..Default::default() };
    let r = compute(&[point(-20, 0.5), point(-10, 0.375), point(0, 0.4)], 0.4, now(), None, Some(&o));
    assert_eq!(r.sample_count, 3);
}
#[test]
fn sample_count_and_span() {
    assert_eq!(run(&[point(0, 0.21)], 0.21).status, ForecastStatus::Collecting);
    let r = run(&[point(-10,0.20), point(0,0.21)], 0.21);
    assert_eq!(r.status, ForecastStatus::Depleting); near(r.rate_per_hour,0.06,0.002);
    assert_eq!(run(&[point(-1,0.20),point(0,0.21)],0.21).status, ForecastStatus::Collecting);
    assert_eq!(run(&series(-4,0,2,|h| 0.20+0.02*h),0.202).status, ForecastStatus::Collecting);
    assert_eq!(run(&series(-10,0,5,|h| 0.20+0.06*h),0.21).status, ForecastStatus::Depleting);
    assert_eq!(run(&[],1.0).status, ForecastStatus::Collecting);
}
#[test]
fn slow_rate_and_text() {
    let slow = run(&series(-180,0,10,|h| 0.10+0.002*h),0.106);
    assert_eq!(forecast_rate(&slow), "0.033%/10분");
    assert!(!forecast_rate(&slow).contains('p'));
    let mut sample = slow.clone();
    for (rate, text) in [(0.0,"0%/10분"),(0.006,"0.1%/10분"),(0.06,"1%/10분"),(0.074,"1.2%/10분")] {
        sample.rate_per_hour = rate; assert_eq!(forecast_rate(&sample),text);
    }
}
#[test]
fn depleted_reset_first_far() {
    assert_eq!(run(&series(-180,0,10,|h| 0.10+0.30*h),1.0).status,ForecastStatus::Depleted);
    let s = series(-180,0,10,|h| 0.10+0.02*h);
    let r = compute(&s,0.50,now(),Some(now()+Duration::hours(3)),None);
    assert_eq!(r.status,ForecastStatus::ResetsFirst); assert!(r.depletes_at.is_some());
    let o = ForecastOptions { idle_rate_per_hour: 0.0005, ..Default::default() };
    let r = compute(&series(-180,0,10,|h| 0.10+0.0015*h),0.10,now(),None,Some(&o));
    assert_eq!(r.status,ForecastStatus::Far); near(hours(r.time_left.unwrap()),600.0,1.0);
}
#[test]
fn falling_and_noisy_slopes() {
    assert_eq!(run(&series(-180,0,10,|h| 0.60-0.033*h),0.60).status,ForecastStatus::Idle);
    let r = run(&series(-180,0,10,|h| 0.50-0.0004*h),0.50);
    assert_eq!(r.status,ForecastStatus::Idle); assert_eq!(r.rate_per_hour,0.0);
    let noisy: Vec<_> = (0..19).map(|i| { let h=-3.0+i as f64/6.0; point(-180+i*10,0.20+0.03*(h+3.0)+if i%2==0 {0.005} else {-0.005}) }).collect();
    near(run(&noisy,0.30).rate_per_hour,0.03,0.002);
}
#[test]
fn genuine_gap_is_cut_and_restart_clusters_are_not() {
    let mut gap = series(-420,-360,10,|h| 0.10+0.20*(h+7.0));
    gap.extend(series(-60,0,10,|h| 0.30+0.20*(h+1.0)));
    let o = ForecastOptions { recent_window: Duration::hours(8), ..Default::default() };
    let r = compute(&gap,0.50,now(),None,Some(&o));
    assert_eq!(r.sample_count,7); assert_eq!(r.status,ForecastStatus::Depleting); near(r.rate_per_hour,0.20,0.002);
    let mut restarted = series(-180,0,10,|h| 0.20+0.10*(h+3.0));
    restarted.push(UsagePoint {at:now()-Duration::seconds(40),used:0.50});
    restarted.push(UsagePoint {at:now()-Duration::seconds(10),used:0.50});
    let r = run(&restarted,0.50);
    assert_eq!(r.status,ForecastStatus::Depleting); assert_eq!(r.sample_count,21); near(r.rate_per_hour,0.10,0.002);
}
#[test]
fn window_inclusive_future_filtered_and_equal_gap_not_cut() {
    let mut s = series(-180,0,10,|h| 0.5+0.02*h);
    s.push(point(-181, 0.0)); s.push(point(1,0.9));
    assert_eq!(run(&s,0.5).sample_count,19);
    // Median gap 10min, threshold 40min; equality does not cut.
    let s = vec![point(-60,0.1),point(-50,0.11),point(-40,0.12),point(0,0.13)];
    assert_eq!(run(&s,0.13).sample_count,4);
}
#[test]
fn display_all_states_and_source_duration_quirk() {
    assert_eq!(duration(Duration::seconds(0)),"1분");
    assert_eq!(duration(Duration::minutes(72)),"1시간 12분");
    assert_eq!(duration(Duration::hours(27)),"1일 3시간");
    let mut r = run(&[point(-10,0.20),point(0,0.21)],0.21);
    r.depletes_at=Some(now()+Duration::minutes(72));
    assert_eq!(forecast_short(&r,now()),"1%/10분 → 1시간 12분 남음");
    assert_eq!(forecast_detail(&r,now()),"1%/10분 소모 · 소진까지 1시간 12분 남음");
    r.depletes_at=Some(now()+Duration::hours(4));
    assert_eq!(forecast_short(&r,now()),"1%/10분 → 4시 남음"); // source's [..^4]
    r.depletes_at=None;
    assert_eq!(forecast_short(&r,now()),"1%/10분 → —");
    r.status=ForecastStatus::ResetsFirst;
    assert_eq!(forecast_short(&r,now()),"리셋 먼저"); assert!(forecast_detail(&r,now()).ends_with("— 이지만 리셋이 먼저"));
    r.status=ForecastStatus::Far; r.time_left=Some(Duration::hours(25));
    assert_eq!(forecast_short(&r,now()),"여유"); assert_eq!(forecast_detail(&r,now()),"1%/10분 소모 · 고갈까지 1일 1시간 이상");
    r.status=ForecastStatus::Depleted; assert_eq!(forecast_short(&r,now()),"소진됨"); assert_eq!(forecast_detail(&r,now()),"이미 소진됨");
    r.status=ForecastStatus::Collecting; assert_eq!(forecast_short(&r,now()),"측정 중");
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);
fn test_dir() -> PathBuf {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-data")
        .join(format!("{}-{}",std::process::id(),COUNTER.fetch_add(1,Ordering::Relaxed)));
    fs::create_dir_all(&p).unwrap(); p
}
#[test]
fn history_record_prune_and_series_isolation() {
    let mut h = UsageHistory::new(); h.retention = Duration::days(7);
    assert_eq!(UsageHistory::key("codex",UsageWindow::Primary),"codex|Primary");
    h.record("codex",UsageWindow::Primary,-1.0,now()-Duration::days(7));
    h.record("codex",UsageWindow::Primary,2.0,now());
    h.record("codex",UsageWindow::Primary,0.5,now());
    h.record("codex",UsageWindow::Primary,0.5,now()-Duration::minutes(1));
    h.record("codex",UsageWindow::Secondary,0.3,now()-Duration::days(8));
    assert_eq!(h.total_samples(),3);
    let s=h.points("codex",UsageWindow::Primary); assert_eq!((s[0].used,s[1].used),(0.0,1.0));
    h.prune(now()); assert_eq!(h.total_samples(),2); assert_eq!(h.points("codex",UsageWindow::Primary).len(),2);
    assert!(h.points("codex",UsageWindow::Secondary).is_empty());
}
#[test]
fn cap_on_record_not_on_load() {
    let h = UsageHistory::new();
    for i in 0..1011 { h.record("p",UsageWindow::Primary,0.5,now()+Duration::minutes(i)); }
    let s=h.points("p",UsageWindow::Primary); assert_eq!(s.len(),1008); assert_eq!(s[0].at,now()+Duration::minutes(3));
    let dir=test_dir(); let file=dir.join("loaded.json");
    let points: Vec<_>=(0..1010).map(|i| UsagePoint{at:now()+Duration::minutes(i),used:0.5}).collect();
    fs::write(&file,serde_json::json!({"p|Primary":points}).to_string()).unwrap();
    let (h,w)=UsageHistory::load(&file); assert!(w.is_none()); assert_eq!(h.total_samples(),1010);
    h.record("p",UsageWindow::Primary,0.5,now()+Duration::minutes(1010)); assert_eq!(h.total_samples(),1008);
    fs::remove_dir_all(dir).unwrap();
}
#[test]
fn json_schema_sort_clamp_round_offset_and_replace() {
    let dir=test_dir(); let file=dir.join("nested/history.json"); fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file,r#"{"codex|Primary":[{"at":"2026-01-01T09:10:00+09:00","used":1.7},{"at":"2026-01-01T00:00:00Z","used":-0.5}],"codex|Secondary":[]}"#).unwrap();
    let (h,w)=UsageHistory::load(&file); assert!(w.is_none()); let p=h.points("codex",UsageWindow::Primary);
    assert_eq!(p.len(),2); assert_eq!(p[0].used,0.0); assert_eq!(p[1].used,1.0); assert_eq!(p[1].at.offset().local_minus_utc(),9*3600);
    h.record("codex",UsageWindow::Secondary,0.123456,now());
    assert_eq!(h.save(&file),None); // replace an existing file on Windows too
    let json:serde_json::Value=serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(json["codex|Secondary"][0]["used"],0.1235);
    assert_eq!(json["codex|Primary"][1]["at"],"2026-01-01T09:10:00+09:00");
    let (again,w)=UsageHistory::load(&file); assert!(w.is_none()); assert_eq!(again.total_samples(),3);
    assert!(!file.with_extension("json.tmp").exists()); fs::remove_dir_all(dir).unwrap();
}
#[test]
fn missing_null_invalid_and_default_json_fields() {
    let dir=test_dir(); let file=dir.join("history.json");
    let (h,w)=UsageHistory::load(&file); assert!(w.is_none()); assert_eq!(h.total_samples(),0);
    fs::write(&file,"null").unwrap(); let (_,w)=UsageHistory::load(&file); assert!(w.is_none());
    fs::write(&file,"{broken").unwrap(); let (h,w)=UsageHistory::load(&file); assert_eq!(h.total_samples(),0); assert_eq!(w.unwrap(),"사용 이력을 읽지 못했습니다 (JsonException) — 빈 이력으로 시작합니다.");
    fs::write(&file,r#"{"p|Primary":[{}]}"#).unwrap(); let (h,w)=UsageHistory::load(&file); assert!(w.is_none()); assert_eq!(h.points("p",UsageWindow::Primary)[0].used,0.0);
    fs::remove_dir_all(dir).unwrap();
}
#[test]
fn loads_both_windows_with_timezone_offsets() {
    let dir=test_dir(); let file=dir.join("source.json");
    fs::write(
        &file,
        r#"{
            "codex|Primary":[{"at":"2026-01-01T09:10:00+09:00","used":0.1235}],
            "codex|Secondary":[{"at":"2026-01-01T00:10:00Z","used":0.42}]
        }"#,
    ).unwrap();
    let (h, warning) = UsageHistory::load(&file);
    assert_eq!(warning, None);
    let p=h.points("codex", UsageWindow::Primary);
    assert_eq!(p.len(),1); assert_eq!(p[0].used,0.1235);
    assert_eq!(p[0].at.offset().local_minus_utc(),9*3600);
    assert_eq!(h.points("codex", UsageWindow::Secondary)[0].used,0.42);
    fs::remove_dir_all(dir).unwrap();
}
#[test]
fn save_failure_is_nonfatal() {
    let dir=test_dir(); let file=dir.join("not-directory"); fs::write(&file,"x").unwrap();
    let h=UsageHistory::new(); assert!(h.save(file.join("history.json")).is_some());
    fs::remove_dir_all(dir).unwrap();
}

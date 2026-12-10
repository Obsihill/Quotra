use chrono::{DateTime, Utc};
use quotra_claude_cli::parse_usage_capture;
use serde_json::Value;

// Unix-relative 100 ns ticks preserve the full precision of DateTimeOffset,
// including negative instants and dates outside chrono's i64 nanosecond range.
fn ticks(value: Option<DateTime<Utc>>) -> Option<i64> {
    value.map(|v| {
        assert_eq!(
            v.timestamp_subsec_nanos() % 100,
            0,
            "not .NET tick precision"
        );
        v.timestamp() * 10_000_000 + i64::from(v.timestamp_subsec_nanos() / 100)
    })
}

#[test]
fn pinned_csharp_reset_oracle() {
    let cases: Vec<Value> = serde_json::from_str(include_str!("oracle_resets.json")).unwrap();
    assert_eq!(cases.len(), 1102);
    let at = DateTime::parse_from_rfc3339("2026-10-15T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let mut mismatches = Vec::new();
    for (i, case) in cases.iter().enumerate() {
        let result = parse_usage_capture(case["capture"].as_str().unwrap(), at);
        let agrees = match result {
            None => !case["accepted"].as_bool().unwrap(),
            Some(usage) => {
                // Do not round Rust's value when comparing against ticks.
                let precision_ok = [usage.weekly.resets_at, usage.session.resets_at]
                    .into_iter()
                    .flatten()
                    .all(|v| v.timestamp_subsec_nanos() % 100 == 0);
                case["accepted"].as_bool().unwrap()
                    && (usage.weekly.used - case["weekly"].as_f64().unwrap()).abs() < 1e-12
                    && (usage.session.used - case["session"].as_f64().unwrap()).abs() < 1e-12
                    && precision_ok
                    && ticks(usage.weekly.resets_at) == case["weekly_ticks"].as_i64()
                    && ticks(usage.session.resets_at) == case["session_ticks"].as_i64()
            }
        };
        if !agrees {
            mismatches.push(i);
        }
    }
    assert!(
        mismatches.is_empty(),
        "{} of {} C# reset cases differ: {:?}",
        mismatches.len(),
        cases.len(),
        mismatches
    );
}

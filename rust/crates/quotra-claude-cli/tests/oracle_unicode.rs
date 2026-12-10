use chrono::{DateTime, Utc};
use quotra_claude_cli::parse_usage_capture;
use serde_json::Value;

#[test]
fn csharp_percent_unicode_oracle() {
    let cases: Vec<Value> = serde_json::from_str(include_str!("oracle_unicode.json")).unwrap();
    assert_eq!(cases.len(), 168);
    let at = DateTime::parse_from_rfc3339("2026-10-15T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    // These known mismatches are deliberately fail-closed: C# treats some
    // numeric prefixes (including supplementary digits) and Unicode suffixes
    // as boundaries. Rust rejects potentially truncated percentages/tokens.
    // Freeze the indices AND direction; any new/different mismatch fails.
    let conservative = [
        6, 7, 8, 9, 10, 11, 18, 19, 28, 29, 30, 31, 32, 33, 34, 35, 50, 51, 58, 59, 70, 71, 90, 91,
        92, 93, 94, 95, 102, 103, 112, 113, 114, 115, 116, 117, 118, 119, 134, 135, 142, 143, 154,
        155,
    ];
    let mut mismatches = Vec::new();
    for (i, case) in cases.iter().enumerate() {
        let capture = case["capture"].as_str().unwrap();
        let parsed = parse_usage_capture(capture, at);
        let agrees = match parsed {
            None => !case["accepted"].as_bool().unwrap(),
            Some(ref usage) => {
                case["accepted"].as_bool().unwrap()
                    && (usage.session.used - case["session"].as_f64().unwrap()).abs() < 1e-12
                    && (usage.weekly.used - case["weekly"].as_f64().unwrap()).abs() < 1e-12
            }
        };
        if !agrees {
            assert!(
                case["accepted"].as_bool().unwrap() && parsed.is_none(),
                "unexpected mismatch direction at {i}: {capture:?} / {parsed:?}"
            );
            mismatches.push(i);
        }
    }
    assert_eq!(mismatches, conservative, "changed C# discrepancy indices");
}

#[test]
fn ascii_usage_keywords_are_case_insensitive_but_long_s_is_not_accepted() {
    let at = DateTime::parse_from_rfc3339("2026-10-15T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let valid = "Current session\n12% UsEd\nCurrent week (all models)\n58% ReMaInInG";
    let usage = parse_usage_capture(valid, at).unwrap();
    assert_eq!((usage.session.used, usage.weekly.used), (0.12, 0.42));
    for bad in [
        "Current session\n12% uſed\nCurrent week (all models)\n42% used",
        "Current session\n12% used\nCurrent week (all models)\n42% UſED",
    ] {
        assert!(parse_usage_capture(bad, at).is_none());
    }
}

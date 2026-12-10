//! Synthetic cases checked against CodexUsageParser at the pinned C# revision.
use chrono::{TimeZone, Utc};
use quotra_providers::codex;

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 12, 0, 0, 0).unwrap()
}

#[test]
fn duplicate_properties_keep_enumeration_order_but_lookup_uses_last() {
    // Outputs from pinned C# CodexUsageParser.TryParse, with a fixed clock.
    // EnumerateObject visits both duplicates; TryGetProperty picks the last.
    let usage = codex::parse(r#"{"quota":{"used_percent":20,"window_minutes":10080,"resets_in_seconds":10,"limit_reached":true,"plan":"first"},"quota":{"used_percent":80,"window_minutes":10080,"resets_in_seconds":20,"limit_reached":false,"plan":"second"}}"#, now()).unwrap();
    assert_eq!(usage.weekly_used, Some(0.2));
    assert_eq!(usage.weekly_resets_in, Some(10.0));
    assert_eq!(usage.limit_reached, Some(true));
    assert_eq!(usage.plan, "first");
    assert_eq!(usage.windows_summary, "10080m:20%, 10080m:80%");

    let usage = codex::parse(r#"{"used_percent":20,"used_percent":80,"window_minutes":10080}"#, now()).unwrap();
    assert_eq!(usage.weekly_used, Some(0.8));
    assert_eq!(usage.windows_summary, "10080m:80%");
    let usage = codex::parse(r#"{"plan":"first","plan":"second","used_percent":20,"window_minutes":10080}"#, now()).unwrap();
    assert_eq!(usage.plan, "first");

    // Escaped property names compare after JSON decoding, and reversing input
    // reverses the tie winner. Last invalid lookup falls through to an alias.
    let usage = codex::parse(r#"{"\u0071uota":{"used_percent":20,"window_minutes":10080},"quota":{"used_percent":80,"window_minutes":10080}}"#, now()).unwrap();
    assert_eq!(usage.weekly_used, Some(0.2));
    assert_eq!(usage.windows_summary, "10080m:20%, 10080m:80%");
    let usage = codex::parse(r#"{"quota":{"used_percent":80,"window_minutes":10080},"quota":{"used_percent":20,"window_minutes":10080}}"#, now()).unwrap();
    assert_eq!(usage.weekly_used, Some(0.8));
    assert_eq!(usage.windows_summary, "10080m:80%, 10080m:20%");
    let usage = codex::parse(r#"{"used_percent":20,"used_percent":null,"used":0.6,"window_minutes":10080,"limit_reached":true,"limit_reached":false}"#, now()).unwrap();
    assert_eq!(usage.weekly_used, Some(0.6));
    assert_eq!(usage.limit_reached, Some(false));
    assert_eq!(usage.windows_summary, "10080m:60%");
    // A non-boolean last property falls back to the inherited context.
    let usage = codex::parse(r#"{"limit_reached":true,"group":[{"limit_reached":false,"limit_reached":null,"used_percent":30,"window_minutes":10080,"child":{"used_percent":40,"window_minutes":10080}}]}"#, now()).unwrap();
    assert_eq!(usage.weekly_used, Some(0.3));
    assert_eq!(usage.limit_reached, Some(true));
    assert_eq!(usage.windows_summary, "10080m:30%, 10080m:40%");
}

#[test]
fn fractional_json_numbers_parse_with_unified_serde_features() {
    // Also run this case with --features serde_json/arbitrary_precision: that
    // optional transitive feature must not turn numeric fields into objects.
    let usage = codex::parse(r#"{"used":0.42,"window_minutes":10080}"#, now()).unwrap();
    assert_eq!(usage.weekly_used, Some(0.42));
}

#[test]
fn sentinel_like_names_are_real_objects_in_direct_usage() {
    for key in ["$serde_json::private::Number", "$serde_json::private::RawValue", "\\u0024serde_json::private::Number"] {
        let text = format!(r#"{{"{key}":{{"quota":{{"used_percent":20,"window_minutes":10080}},"quota":{{"used_percent":80,"window_minutes":10080}}}}}}"#);
        let usage = codex::parse(&text, now()).unwrap();
        assert_eq!(usage.weekly_used, Some(0.2), "{key}");
        assert_eq!(usage.windows_summary, "10080m:20%, 10080m:80%", "{key}");
    }
}

#[test]
fn numeric_and_full_document_errors_follow_the_resolved_serde_configuration() {
    // Compare against the old Value path: arbitrary_precision may accept an
    // overrange number even when as_f64 returns None. In that case the next
    // alias is considered; invalid overwritten or unrelated properties still fail.
    for number in ["0.42", "-0", "1e-999", "1e400", "18446744073709551616"] {
        let text = format!(r#"{{"used_percent":{number},"used":0.42,"window_minutes":10080}}"#);
        let reference = serde_json::from_str::<serde_json::Value>(&text);
        let actual = codex::parse(&text, now());
        match reference {
            Err(_) => assert_eq!(actual.unwrap_err().0, "JSON 이 아닙니다.", "{number}"),
            Ok(v) => {
                let used = v["used_percent"].as_f64().map(|n| n / 100.0).unwrap_or(0.42);
                if used.is_finite() && used >= 0.0 {
                    assert_eq!(actual.unwrap().weekly_used, Some(used.clamp(0.0, 1.0)), "{number}");
                } else {
                    assert!(actual.is_err(), "{number}");
                }
            }
        }
    }
    for text in [r#"{"used_percent":20,"window_minutes":10080,"unused":[1,]}"#, r#"{"unused":[1,],"unused":null,"used_percent":20,"window_minutes":10080}"#, r#"{"used_percent":20,"window_minutes":10080} false"#] {
        assert_eq!(codex::parse(text, now()).unwrap_err().0, "JSON 이 아닙니다.", "{text}");
    }
}

#[test]
fn equal_length_distinct_properties_keep_input_order() {
    let usage = codex::parse(r#"{"z":{"used_percent":20,"window_minutes":300},"a":{"used_percent":80,"window_minutes":300}}"#, now()).unwrap();
    assert_eq!(usage.session_used, Some(0.2));
    assert_eq!(usage.windows_summary, "300m:20%, 300m:80%");
}

#[test]
fn abbreviated_infinity_is_not_a_numeric_alias() {
    // C# invariant double.TryParse does not recognize Rust's "inf" spelling.
    for text in ["inf", "+Inf", "-INF", "  inf  "] {
        let json = format!(r#"{{"used_percent":"{text}","used":0.42,"window_minutes":10080}}"#);
        let usage = codex::parse(&json, now()).unwrap();
        assert_eq!(usage.weekly_used, Some(0.42), "{text}");
        assert_eq!(usage.windows_summary, "10080m:42%");
    }

    let usage = codex::parse(r#"{"used_percent":20,"window_minutes":"inf","window_seconds":604800,"resets_in_seconds":"inf","reset_after_seconds":90}"#, now()).unwrap();
    assert_eq!(usage.weekly_used, Some(0.2));
    assert_eq!(usage.weekly_resets_in, Some(90.0));

    // Full Infinity and NaN are recognized by C# but invalid as usage; their
    // presence must not cause the parser to choose a lower-priority alias.
    for text in ["Infinity", "NaN", "1e400"] {
        let json = format!(r#"{{"used_percent":"{text}","used":0.42,"window_minutes":10080}}"#);
        assert!(codex::parse(&json, now()).is_err(), "{text}");
    }
    assert!(codex::parse(r#"{"used_percent":"inf","window_minutes":10080}"#, now()).is_err());
    let usage = codex::parse(r#"{"used_percent":"0.5","used":0.42,"window_minutes":10080}"#, now()).unwrap();
    assert_eq!(usage.weekly_used, Some(0.005));
}

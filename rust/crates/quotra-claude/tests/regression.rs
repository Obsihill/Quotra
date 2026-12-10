use chrono::{TimeZone, Utc};
use quotra_claude::{cli, usage};

#[test]
fn cli_iso_reset_dates_and_multiple_hints() {
    let capture="Current session\n17% used\nResets 2026-10-15T18:00:00Z\nCurrent week (all models)\n42% used\nResets 2026-10-19T00:00:00Z";
    let snapshot=cli::parse_usage_capture(capture,Utc.timestamp_opt(0,0).unwrap()).unwrap();
    assert_eq!(snapshot.primary.resets_at.unwrap().to_rfc3339(),"2026-10-19T00:00:00+00:00");
    assert_eq!(snapshot.secondary.unwrap().resets_at.unwrap().to_rfc3339(),"2026-10-15T18:00:00+00:00");
    let ambiguous="Current session\n17% used\nCurrent week (all models)\n42% used\n2026-10-19T00:00:00Z and 2026-10-20T00:00:00Z";
    assert!(cli::parse_usage_capture(ambiguous,Utc.timestamp_opt(0,0).unwrap()).unwrap().primary.resets_at.is_none());
}
#[test]
fn usage_naive_reset_assumes_utc() {
    for date in ["2026-10-19T00:00:00", "2026-10-19 00:00", "2026-10-19"] {
        let input=format!("{{\"seven_day\":{{\"utilization\":42,\"resets_at\":\"{date}\"}}}}");
        assert_eq!(usage::parse_usage(&input,None).unwrap().primary.resets_at.unwrap().to_rfc3339(),"2026-10-19T00:00:00+00:00");
    }
}
// JsonElement.ValueKind rejects selected objects, even if serde_json::Value
// mistakes a private-looking map for a number.
#[test]
fn usage_rejects_selected_object_not_number() {
    for input in [
        r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"}}}"#,
        r#"{"five_hour":{"utilization":{"$serde_json::private::RawValue":"42"}}}"#,
        r#"{"seven_day":{"utilization":5,"utilization":{"$serde_json::private::RawValue":"42"}}}"#,
        r#"{"seven_day":{"utilization":5},"seven_day":{"utiliz\u0061tion":{"$serde_json::private::RawValue":"42"}}}"#,
        r#"{"seven_day":{"utilization":10},"five_hour":{"utilization":{"$serde_json::private::RawValue":"42"}}}"#,
        r#"{"seven_day":{"utilization":{"\u0024serde_json::private::RawValue":"42"}}}"#,
        r#" { "five\u005fhour" : { "utiliz\u0061tion" : { "$serde_json::private::RawValue" : "42" } } } "#,
        r#"{"five\u005fhour":{"utiliz\u0061tion":{"$serde_json::private::Number":"42"}}}"#,
    ] {
        assert_eq!(usage::parse_usage(input, None), Err(quotra_claude::Error::InvalidResponse), "{input}");
    }
}

// Checked against the verbatim ParseUsage and ReadWindow methods at
// 814159d5bcfa8dcd9de1b0733b8f501fb5d5dc68 using JsonDocument.
#[test]
fn usage_selected_object_pinned_oracle_examples() {
    for input in [
        r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"}}}"#,
        r#"{"five_hour":{"utilization":{"$serde_json::private::RawValue":"42"}}}"#,
        r#"{"seven_day":{"utilization":5},"seven_day":{"utiliz\u0061tion":{"$serde_json::private::RawValue":"42"}}}"#,
        r#"{"seven_day":{"utilization":10},"five_hour":{"utilization":{"$serde_json::private::RawValue":"42"}}}"#,
        r#"{"five\u005fhour":{"utiliz\u0061tion":{"$serde_json::private::Number":"42"}}}"#,
        r#"{"seven_day":{"utilization":42,"utilization":null}}"#,
        r#"{"seven_day":{"utilization":42}} trailing"#,
        r#"{"seven_day":{"utilization":42}"#,
    ] {
        assert_eq!(usage::parse_usage(input, None), Err(quotra_claude::Error::InvalidResponse), "{input}");
    }
    for input in [
        r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":0.9999999999999999}}"#,
        r#"{"ignored":{"$serde_json::private::RawValue":"42"},"seven_day":{"utilization":0.9999999999999999}}"#,
    ] {
        assert_eq!(usage::parse_usage(input, None).unwrap().primary.used.to_bits(), 0x3f847ae147ae147a, "{input}");
    }
    let input = r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"}},"seven_day":{"utilization":5}}"#;
    assert_eq!(usage::parse_usage(input, None).unwrap().primary.used.to_bits(), 0x3fa999999999999a);
}

// parse_usage_value deliberately retains its existing API: without the raw
// document it cannot distinguish a coerced object from a genuine number.
#[test]
fn usage_value_retains_predecoded_type_ambiguity() {
    let input = r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"}}}"#;
    if let Ok(decoded) = serde_json::from_str::<serde_json::Value>(input) {
        if decoded["seven_day"]["utilization"].is_number() {
            assert_eq!(usage::parse_usage_value(&decoded, None).unwrap().primary.used, 0.42);
        }
    }
    assert_eq!(usage::parse_usage(input, None), Err(quotra_claude::Error::InvalidResponse));
}

// Exercise both window levels, escaped duplicate names, selected versus
// overwritten/ignored objects and whole-document validation. Replacing the
// ignored overflow provides the previous-decoder baseline for those cases.
#[test]
fn usage_selected_object_matrix_preserves_other_validation() {
    let earlier = [r#"{"$serde_json::private::RawValue":"42"}"#, r#"{"$serde_json::private::Number":"42"}"#, "null", "-1", r#"["}\\\"[",{}]"#];
    let selected = ["42", "-1e-400", "-2.4703282292062328e-324", "1e400", "null", r#""42""#, "[42]", "{}", r#"{"$serde_json::private::RawValue":"42"}"#, r#"{"$serde_json::private::Number":"42"}"#];
    let ignored = ["null", r#"{"$serde_json::private::RawValue":"42"}"#, r#"{"$serde_json::private::Number":"42"}"#, "1e400"];
    let mut count = 0;
    for window in ["seven_day", r#"five\u005fhour"#] {
        for key in ["utilization", r#"utiliz\u0061tion"#] {
            for old in earlier {
                for current in selected {
                    for extra in ignored {
                        let input = format!(r#"{{"{window}":{{"utilization":{old},"{key}":{current}}},"unused":{extra}}}"#);
                        let baseline = if current == "1e400" { input.clone() } else { input.replace("1e400", "0") };
                        let before = serde_json::from_str::<serde_json::Value>(&baseline)
                            .map_err(|_| quotra_claude::Error::InvalidResponse)
                            .and_then(|root| usage::parse_usage_value(&root, None));
                        let after = usage::parse_usage(&input, None);
                        if current.starts_with('{') {
                            assert_eq!(after, Err(quotra_claude::Error::InvalidResponse), "{input}");
                        } else {
                            let corrected_negative = current.parse::<f64>()
                                .is_ok_and(|value| value.is_finite() && value < 0.0);
                            if corrected_negative && before.is_ok() {
                                assert_eq!(after, Err(quotra_claude::Error::InvalidResponse), "{input}");
                            } else {
                                assert_eq!(after.as_ref().map(|_| ()), before.as_ref().map(|_| ()), "{input}");
                            }
                            if current.starts_with('-') {
                                if let (Ok(before), Ok(after)) = (before, after) {
                                    assert_eq!(before.primary.used.to_bits(), after.primary.used.to_bits(), "{input}");
                                }
                            }
                        }
                        count += 1;
                    }
                }
            }
        }
    }
    assert_eq!(count, 800);
}

// The pinned C# JsonElement.TryGetDouble reads the last duplicate property and
// rounds 0.9999999999999999 to the nearest f64, not 1.0.
#[test]
fn usage_percentages_preserve_double_rounding_and_last_duplicate() {
    let cases = [
        r#"{"seven_day":{"utilization":0.9999999999999999}}"#,
        r#"{"seven_day":{"utilization":5,"utilization":0.9999999999999999}}"#,
        r#"{"seven_day":{"utilization":5},"seven_day":{"utilization":0.9999999999999999}}"#,
        r#"{"five_hour":{"utilization":0.9999999999999999}}"#,
        r#"{"five\u005fhour":{"utilization":0.9999999999999999}}"#,
        r#"{"five_hour":{"utiliz\u0061tion":0.9999999999999999}}"#,
    ];
    for input in cases {
        let actual = usage::parse_usage(input, None).unwrap().primary.used;
        assert_eq!(actual.to_bits(), (0.9999999999999999_f64 / 100.0).to_bits(), "{input}");
    }
    let both = usage::parse_usage(r#"{"seven_day":{"utilization":10},"five_hour":{"utilization":0.9999999999999999}}"#, None).unwrap();
    assert_eq!(both.secondary.unwrap().used.to_bits(), (0.9999999999999999_f64 / 100.0).to_bits());
    let last_wins = usage::parse_usage(r#"{"seven_day":{"utilization":0.9999999999999999,"utilization":5}}"#, None).unwrap();
    assert_eq!(last_wins.primary.used, 0.05);
    for input in [
        r#"{"seven_day":{"utilization":0.9999999999999999,"utilization":null}}"#,
        r#"{"seven_day":{"utilization":"0.9999999999999999"}}"#,
        r#"{"seven_day":{"utilization":-1}}"#,
        r#"{"seven_day":{"utilization":42},"five_hour":{"utilization":-1}}"#,
    ] {
        assert_eq!(usage::parse_usage(input, None), Err(quotra_claude::Error::InvalidResponse), "{input}");
    }
}

// The original ClaudeUsageSource.cs at 814159d5bcfa8dcd9de1b0733b8f501fb5d5dc68
// uses JsonDocument and last-property TryGetProperty. An ignored nested object
// may legally have this serde-private-looking name; it must not prevent recovery
// of the selected utilization's original numeric text after Value validation.
#[test]
fn usage_precision_survives_ignored_rawvalue_sentinel() {
    let cases = [
        r#"{"ignored":{"$serde_json::private::RawValue":"42"},"seven_day":{"utilization":0.9999999999999999}}"#,
        r#"{"seven_day":{"ignored":{"$serde_json::private::RawValue":"42"},"utilization":0.9999999999999999}}"#,
        r#"{"seven_day":{"utilization":5,"nested":[{"$serde_json::private::RawValue":"42"}],"utilization":0.9999999999999999}}"#,
        r#"{"ignored":{"$serde_json::private::RawValue":"42"},"seven_day":{"utilization":5},"seven_day":{"utilization":0.9999999999999999}}"#,
        r#"{"five\u005fhour":{"ignored":{"$serde_json::private::RawValue":"42"},"utiliz\u0061tion":0.9999999999999999}}"#,
    ];
    for input in cases {
        assert_eq!(usage::parse_usage(input, None).unwrap().primary.used.to_bits(),
            (0.9999999999999999_f64 / 100.0).to_bits(), "{input}");
    }
    let both = usage::parse_usage(r#"{"seven_day":{"utilization":10},"five_hour":{"ignored":{"$serde_json::private::RawValue":"42"},"utilization":0.9999999999999999}}"#, None).unwrap();
    assert_eq!(both.secondary.unwrap().used.to_bits(), (0.9999999999999999_f64 / 100.0).to_bits());
    let last = usage::parse_usage(r#"{"seven_day":{"ignored":{"$serde_json::private::RawValue":"42"},"utilization":0.9999999999999999,"utilization":5}}"#, None).unwrap();
    assert_eq!(last.primary.used, 0.05);
    // Earlier non-object windows are ignored by the last-property lookup.
    for earlier in ["null", "true", "1", "\"text\"", "[1,{}]"] {
        let input = format!(r#"{{"seven_day":{earlier},"seven_day":{{"utilization":0.9999999999999999}}}}"#);
        assert_eq!(usage::parse_usage(&input, None).unwrap().primary.used.to_bits(),
            (0.9999999999999999_f64 / 100.0).to_bits(), "{input}");
    }
}

// JsonDocument.TryGetProperty selects the last duplicate even if an earlier
// utilization object resembles serde_json's private RawValue representation.
#[test]
fn usage_precision_survives_overwritten_rawvalue_sentinel() {
    // The first four cases, both-window case, last-value case and invalid cases
    // were checked with the verbatim pinned C# methods (bit-exact output).
    let cases = [
        r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":0.9999999999999999}}"#,
        r#"{"five_hour":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":0.9999999999999999}}"#,
        r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":5},"seven_day":{"utiliz\u0061tion":0.9999999999999999}}"#,
        r#"{"five\u005fhour":{"utiliz\u0061tion":{"nested":[{"$serde_json::private::RawValue":"42"}]},"utilization":0.9999999999999999}}"#,
        // Braces, escaped quotes, Unicode and property-like text inside strings
        // must not affect structural scanning or last-property selection.
        r#" {"seven_day":{"utilization":[{"$serde_json::private::RawValue":"42"}, {"x":"한글 } , \"utilization\": [ { \\"}],"utilization":0.9999999999999999}} "#,
    ];
    for input in cases {
        assert_eq!(usage::parse_usage(input, None).unwrap().primary.used.to_bits(),
            (0.9999999999999999_f64 / 100.0).to_bits(), "{input}");
    }
    let both = usage::parse_usage(r#"{"seven_day":{"utilization":1},"five_hour":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":0.9999999999999999}}"#, None).unwrap();
    assert_eq!(both.secondary.unwrap().used.to_bits(), (0.9999999999999999_f64 / 100.0).to_bits());
    let last = usage::parse_usage(r#"{"seven_day":{"utilization":0.9999999999999999,"utilization":{"$serde_json::private::RawValue":"42"},"utilization":5}}"#, None).unwrap();
    assert_eq!(last.primary.used.to_bits(), 0.05_f64.to_bits());
    // JsonDocument rejects a selected object even if Value decodes it as a number.
    let selected_sentinel = r#"{"seven_day":{"utilization":0.9999999999999999,"utilization":{"$serde_json::private::RawValue":"42"}}}"#;
    assert_eq!(usage::parse_usage(selected_sentinel, None), Err(quotra_claude::Error::InvalidResponse));
    for input in [
        r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":null}}"#,
        r#"{"seven_day":{"utilization":0.9999999999999999}} trailing"#,
    ] {
        assert_eq!(usage::parse_usage(input, None), Err(quotra_claude::Error::InvalidResponse), "{input}");
    }
}

// Expected results were checked with the pinned C# ParseUsage/ReadWindow and
// JsonDocument: the last selected raw number is rounded before sign checking.
#[test]
fn usage_selected_underflow_matches_pinned_csharp() {
    for input in [
        r#"{"seven_day":{"utilization":-2.4703282292062328e-324}}"#,
        r#"{"five_hour":{"utilization":-2.4703282292062328e-324}}"#,
        r#"{"seven_day":{"utilization":1},"five_hour":{"utilization":-2.4703282292062328e-324}}"#,
        r#"{"seven_day":{"utilization":42,"utiliz\u0061tion":-2.4703282292062328e-324}}"#,
        r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":-2.4703282292062328e-324}}"#,
    ] {
        assert_eq!(usage::parse_usage(input, None), Err(quotra_claude::Error::InvalidResponse), "{input}");
    }
    for input in [
        r#"{"seven_day":{"utilization":-2.4703282292062327e-324}}"#,
        r#"{"seven_day":{"utilization":-1e-400}}"#,
        r#"{"seven_day":{"utilization":-2.4703282292062328e-324,"utilization":42}}"#,
        r#"{"seven_day":{"utilization":-2.4703282292062328e-324},"seven\u005fday":{"utilization":42}}"#,
        r#"{"unused":-2.4703282292062328e-324,"seven_day":{"utilization":42}}"#,
    ] {
        assert!(usage::parse_usage(input, None).is_ok(), "{input}");
    }
    for input in [
        r#"{"seven_day":{"utilization":-2.4703282292062328e-324,"utilization":42}} trailing"#,
        r#"{"seven_day":{"utilization":-2.4703282292062328e-324,"utilization":42}"#,
    ] {
        assert_eq!(usage::parse_usage(input, None), Err(quotra_claude::Error::InvalidResponse), "{input}");
    }
    for input in [
        r#"{"seven_day":{"utilization":-2.4703282292062327e-324}}"#,
        r#"{"seven_day":{"utilization":-1e-400}}"#,
    ] {
        assert_eq!(usage::parse_usage(input, None).unwrap().primary.used.to_bits(), (-0.0_f64).to_bits(), "{input}");
    }
    // The Value API remains feature-dependent and receives no raw token.
    let text = r#"{"seven_day":{"utilization":-2.4703282292062328e-324}}"#;
    let decoded: serde_json::Value = serde_json::from_str(text).unwrap();
    let value_result = usage::parse_usage_value(&decoded, None);
    if decoded["seven_day"]["utilization"].as_f64().unwrap() == 0.0 {
        assert_eq!(value_result.unwrap().primary.used.to_bits(), (-0.0_f64).to_bits());
    } else {
        assert_eq!(value_result, Err(quotra_claude::Error::InvalidResponse));
    }
}

// Overflow selection expectations are checked against pinned C#; malformed
// strings retain the stronger existing serde validation even if C# accepts them.
#[test]
fn usage_ignored_and_overwritten_overflow_matches_pinned_csharp() {
    for input in [
        r#"{"seven_day":{"utilization":1e400,"utilization":42}}"#,
        r#"{"seven_day":{"utilization":1e400},"seven\u005fday":{"utilization":42}}"#,
        r#"{"unused":1e400,"seven_day":{"utilization":42}}"#,
        r#"{"unused":[{"deep":-1e400}],"seven_day":{"utilization":42}}"#,
        r#"{"five_hour":{"utilization":1e400,"utiliz\u0061tion":42}}"#,
        r#"{"unused":"1e400 } \\\"","seven_day":{"utilization":42},"other":1e400}"#,
        r#"{"seven_day":{"utilization":42},"five_hour":1e400,"five_hour":null}"#,
    ] {
        assert_eq!(usage::parse_usage(input, None).unwrap().primary.used.to_bits(), 0.42_f64.to_bits(), "{input}");
    }
    for input in [
        r#"{"seven_day":{"utilization":42,"utilization":1e400}}"#,
        r#"{"unused":1e400,"seven_day":{"utilization":1e400}}"#,
        r#"{"unused":1e400,"seven_day":{"utilization":-1e400}}"#,
        r#"{"seven_day":{"utilization":42},"five_hour":{"utilization":1e400}}"#,
        r#"{"seven_day":{"utilization":42},"seven_day":1e400}"#,
        r#"{"unused":1e400,"seven_day":{"utilization":42}} trailing"#,
        r#"{"unused":1e400,"seven_day":{"utilization":42},}"#,
        r#"{"unused":1e400,"seven_day":{"utilization":42}"#,
        r#"{"unused":1e400,"bad":01,"seven_day":{"utilization":42}}"#,
        r#"{"unused":1e400,"bad":1e+,"seven_day":{"utilization":42}}"#,
        r#"{"unused":1e400,"bad":"\uD800","seven_day":{"utilization":42}}"#,
    ] {
        assert_eq!(usage::parse_usage(input, None), Err(quotra_claude::Error::InvalidResponse), "{input}");
    }
}

// These boundary decisions were checked against the pinned C# methods using
// JsonDocument. Selected, overwritten and escaped duplicates exercise both
// window levels, including a secondary window and a separate ignored overflow.
#[test]
fn usage_selected_finite_max_boundary_matches_pinned_csharp() {
    let finite = ["1.7976931348623157e308", "1.7976931348623158e308"];
    for number in finite {
        assert!(number.parse::<f64>().unwrap().is_finite());
        for window in ["seven_day", "five_hour", r#"seven\u005fday"#, r#"five\u005fhour"#] {
            for input in [
                format!(r#"{{"{window}":{{"utilization":{number}}}}}"#),
                format!(r#"{{"{window}":{{"utilization":4,"utiliz\u0061tion":{number}}},"unused":1e400}}"#),
                format!(r#"{{"{window}":{{"utilization":4}},"{window}":{{"utilization":{number}}}}}"#),
            ] {
                assert_eq!(usage::parse_usage(&input, None).unwrap().primary.used.to_bits(), 1.0_f64.to_bits(), "{input}");
            }
            let overwritten = format!(r#"{{"{window}":{{"utilization":{number},"utilization":42}}}}"#);
            assert_eq!(usage::parse_usage(&overwritten, None).unwrap().primary.used.to_bits(), 0.42_f64.to_bits(), "{overwritten}");
            let overwritten_window = format!(r#"{{"{window}":{{"utilization":{number}}},"{window}":{{"utilization":42}}}}"#);
            assert_eq!(usage::parse_usage(&overwritten_window, None).unwrap().primary.used.to_bits(), 0.42_f64.to_bits(), "{overwritten_window}");
        }
        let both = format!(r#"{{"seven_day":{{"utilization":{number}}},"five_hour":{{"utilization":{number}}}}}"#);
        let snapshot = usage::parse_usage(&both, None).unwrap();
        assert_eq!(snapshot.primary.used.to_bits(), 1.0_f64.to_bits());
        assert_eq!(snapshot.secondary.unwrap().used.to_bits(), 1.0_f64.to_bits());
    }
    for invalid in ["-1", "1e400", "null", r#""1.7976931348623158e308""#, "{}"] {
        for (primary, secondary) in [("1.7976931348623158e308", invalid), (invalid, "1.7976931348623158e308")] {
            let both = format!(r#"{{"seven_day":{{"utilization":{primary}}},"five_hour":{{"utilization":{secondary}}}}}"#);
            assert_eq!(usage::parse_usage(&both, None), Err(quotra_claude::Error::InvalidResponse), "{both}");
        }
    }
    for number in ["-1.7976931348623158e308", "1.7976931348623159e308", "-1.7976931348623159e308", "1e400"] {
        for window in ["seven_day", "five_hour"] {
            let selected = format!(r#"{{"unused":1e400,"{window}":{{"utilization":{number}}}}}"#);
            assert_eq!(usage::parse_usage(&selected, None), Err(quotra_claude::Error::InvalidResponse), "{selected}");
            let overwritten = format!(r#"{{"{window}":{{"utilization":{number},"utilization":42}}}}"#);
            assert_eq!(usage::parse_usage(&overwritten, None).unwrap().primary.used.to_bits(), 0.42_f64.to_bits(), "{overwritten}");
        }
    }
}

#[test]
fn usage_selected_finite_max_retry_preserves_full_validation() {
    let number = "1.7976931348623158e308";
    for window in ["seven_day", "five_hour"] {
        let text = format!(r#"{{"unused":[1e400,{{"text":"escaped \" text"}}],"{window}":{{"utilization":{number}}}}}"#);
        assert!(usage::parse_usage(&text, None).is_ok());
        for end in 0..text.len() {
            assert_eq!(usage::parse_usage(&text[..end], None), Err(quotra_claude::Error::InvalidResponse), "prefix {end}");
        }
        for suffix in [" x", " {}", ",", "]", "\u{0000}"] {
            assert_eq!(usage::parse_usage(&format!("{text}{suffix}"), None), Err(quotra_claude::Error::InvalidResponse));
        }
        for bad in ["01", "1e+", "NaN", "1e400x", "1e400.0", "+1", "[}", r#""\uD800""#] {
            let input = format!(r#"{{"bad":{bad},"{window}":{{"utilization":{number}}}}}"#);
            assert_eq!(usage::parse_usage(&input, None), Err(quotra_claude::Error::InvalidResponse), "{input}");
        }
        for bad_number in ["01.7976931348623158e308", "+1.7976931348623158e308", "--1.7976931348623158e308",
            "1.7976931348623158e+", "1.7976931348623158e308x", "1.7976931348623158e308.0",
            "1.7976931348623158e308 0", "1.7976931348623158e308e308"] {
            let input = format!(r#"{{"unused":1e400,"{window}":{{"utilization":{bad_number}}}}}"#);
            assert_eq!(usage::parse_usage(&input, None), Err(quotra_claude::Error::InvalidResponse), "{input}");
        }
        let selected = text.find(number).unwrap();
        let ignored = text.find("1e400").unwrap();
        let mut rejected = 0;
        for index in 0..text.len() {
            if (selected..selected + number.len()).contains(&index) || (ignored..ignored + 5).contains(&index) { continue; }
            for replacement in b"{}[]:,\"\\ abcde019e+-.\t" {
                let mut bytes = text.as_bytes().to_vec();
                bytes[index] = *replacement;
                let mutated = String::from_utf8(bytes).unwrap();
                let baseline = mutated.replace(number, "0").replace("1e400", "0");
                if serde_json::from_str::<serde_json::Value>(&baseline).is_err() {
                    rejected += 1;
                    assert_eq!(usage::parse_usage(&mutated, None), Err(quotra_claude::Error::InvalidResponse), "{mutated}");
                }
            }
        }
        assert!(rejected > 500, "{window}: {rejected}");
        let mut accepted_depths = 0;
        let mut rejected_depths = 0;
        for depth in 100..140 {
            let nested = format!("{}1e400{}", "[".repeat(depth), "]".repeat(depth));
            let input = format!(r#"{{"unused":{nested},"{window}":{{"utilization":{number}}}}}"#);
            let baseline = input.replace(number, "0").replace("1e400", "0");
            let expected = serde_json::from_str::<serde_json::Value>(&baseline).is_ok();
            assert_eq!(usage::parse_usage(&input, None).is_ok(), expected, "{window} depth {depth}");
            if expected { accepted_depths += 1; } else { rejected_depths += 1; }
        }
        assert!(accepted_depths > 0 && rejected_depths > 0);
    }
}

// At this boundary, serde's default decoder can report overflow even though
// the correctly rounded double is finite; C# ignores the unselected token.
#[test]
fn usage_ignored_decoder_overflow_rounded_finite() {
    let number = "1.7976931348623158e308";
    for input in [
        format!(r#"{{"unused":{number},"seven_day":{{"utilization":42}}}}"#),
        format!(r#"{{"seven_day":{{"utilization":{number},"utilization":42}}}}"#),
        format!(r#"{{"seven_day":{{"utilization":{number}}},"seven\u005fday":{{"utilization":42}}}}"#),
    ] {
        assert_eq!(usage::parse_usage(&input, None).unwrap().primary.used.to_bits(), 0.42_f64.to_bits(), "{input}");
    }
    let selected = format!(r#"{{"seven_day":{{"utilization":{number}}},"unused":1e400}}"#);
    assert_eq!(usage::parse_usage(&selected, None).unwrap().primary.used.to_bits(), 1.0_f64.to_bits());
}

#[test]
fn usage_overflow_retry_preserves_syntax_and_recursion() {
    let text = r#"{"unused":[1e400,{"brace":"} , \" [", "more":-1e400}],"seven_day":{"utilization":42}}"#;
    assert!(usage::parse_usage(text, None).is_ok());
    for end in 0..text.len() {
        assert_eq!(usage::parse_usage(&text[..end], None), Err(quotra_claude::Error::InvalidResponse), "prefix {end}");
    }
    for suffix in [" x", " {}", ",", "]", "\u{0000}"] {
        assert_eq!(usage::parse_usage(&format!("{text}{suffix}"), None), Err(quotra_claude::Error::InvalidResponse), "{suffix:?}");
    }
    for invalid in ["1e", "1e+", "01e400", "+1e400", "1e400x", "1e400.0", "--1e400", "1e400 0", "NaN", "Infinity"] {
        let input = format!(r#"{{"unused":1e400,"bad":{invalid},"seven_day":{{"utilization":42}}}}"#);
        assert_eq!(usage::parse_usage(&input, None), Err(quotra_claude::Error::InvalidResponse), "{input}");
    }
    let mut accepted = 0;
    let mut rejected = 0;
    for depth in 100..140 {
        let nested = format!("{}1e400{}", "[".repeat(depth), "]".repeat(depth));
        let input = format!(r#"{{"unused":{nested},"seven_day":{{"utilization":42}}}}"#);
        let baseline = input.replace("1e400", "0");
        let expected = serde_json::from_str::<serde_json::Value>(&baseline).is_ok();
        assert_eq!(usage::parse_usage(&input, None).is_ok(), expected, "depth {depth}");
        if expected { accepted += 1; } else { rejected += 1; }
    }
    assert!(accepted > 0 && rejected > 0);
    let many = format!(r#"{{"seven_day":{{{}"utilization":42}}}}"#, r#""utilization":1e400,"#.repeat(1000));
    assert_eq!(usage::parse_usage(&many, None).unwrap().primary.used.to_bits(), 0.42_f64.to_bits());
}

#[test]
fn usage_overflow_retry_rejects_mutated_invalid_documents() {
    let text = r#"{"unused":1e400,"seven_day":{"utilization":42},"text":"escaped \" text"}"#;
    let overflow = text.find("1e400").unwrap();
    let mut rejected = 0;
    for index in 0..text.len() {
        if (overflow..overflow + 5).contains(&index) { continue; }
        for replacement in b"{}[]:,\"\\ abcde019e+-.\t" {
            let mut bytes = text.as_bytes().to_vec();
            bytes[index] = *replacement;
            let mutated = String::from_utf8(bytes).unwrap();
            let baseline = mutated.replace("1e400", "0");
            if serde_json::from_str::<serde_json::Value>(&baseline).is_err() {
                rejected += 1;
                assert_eq!(usage::parse_usage(&mutated, None), Err(quotra_claude::Error::InvalidResponse), "{mutated}");
            }
        }
    }
    assert!(rejected > 500);
}

// Preserve whole-document validation and other numeric decisions outside the
// selected negative-underflow and ignored-overflow corrections.
#[test]
fn usage_precision_fix_does_not_change_validation() {
    for input in [
        r#"{"seven_day":{"utilization":-1e-400}}"#,
        r#"{"seven_day":{"utilization":-2.4703282292062328e-324}}"#,
        r#"{"seven_day":{"utilization":1e400}}"#,
        r#"{"unused":1e400,"seven_day":{"utilization":42}}"#,
        r#"{"seven_day":{"utilization":1e400,"utilization":42}}"#,
        r#"{"ignored":{"$serde_json::private::RawValue":0},"seven_day":{"utilization":42}}"#,
        r#"{"ignored":{"$serde_json::private::Number":"42"},"seven_day":{"utilization":42}}"#,
        r#"{"seven_day":{"utilization":42,"ignored":{"$serde_json::private::RawValue":"42"}}}"#,
        r#"{"ignored":[{"deep":1e400}],"seven_day":{"utilization":42}}"#,
        r#"{"ignored":{"$serde_json::private::RawValue":"42"},"seven_day":{"utilization":42,"utilization":null}}"#,
        r#"{"ignored":{"$serde_json::private::RawValue":"42"},"seven_day":{"utilization":42},"five_hour":{"utilization":-1}}"#,
        // Earlier sentinel-shaped duplicates remain subject to full validation.
        r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":0.9999999999999999}}"#,
    ] {
        let baseline = if input == r#"{"seven_day":{"utilization":1e400}}"# { input.to_owned() } else { input.replace("1e400", "0") };
        let prior_valid = serde_json::from_str::<serde_json::Value>(&baseline)
            .ok().and_then(|root| usage::parse_usage_value(&root, None).ok()).is_some();
        if input.contains("-2.4703282292062328e-324") {
            assert_eq!(usage::parse_usage(input, None), Err(quotra_claude::Error::InvalidResponse), "{input}");
        } else {
            assert_eq!(usage::parse_usage(input, None).is_ok(), prior_valid, "{input}");
        }
    }
}

#[test]
fn usage_precision_preserves_complete_validation_and_nesting_limit() {
    fn original(input: &str) -> Result<usage::Snapshot, quotra_claude::Error> {
        let value = serde_json::from_str::<serde_json::Value>(input).map_err(|_| quotra_claude::Error::InvalidResponse)?;
        usage::parse_usage_value(&value, None)
    }
    fn check_decision(input: &str) {
        let baseline = if input.contains(r#""utilization":1e400}"#) { input.to_owned() } else { input.replace("1e400", "0") };
        let before = original(&baseline).map(|_| ());
        let after = usage::parse_usage(input, None).map(|_| ());
        if input.contains("-2.4703282292062328e-324") && before.is_ok() {
            assert_eq!(after, Err(quotra_claude::Error::InvalidResponse), "{input}");
        } else {
            assert_eq!(after, before, "{input}");
        }
    }
    let complete = r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":0.9999999999999999},"unused":[1,{"x":"}\\\"["}]}"#;
    assert!(original(complete).is_ok());
    for end in 0..complete.len() {
        assert_eq!(usage::parse_usage(&complete[..end], None), Err(quotra_claude::Error::InvalidResponse));
        check_decision(&complete[..end]);
    }
    check_decision(complete);
    for suffix in [" x", " {}", ",", "]", "\u{0000}"] { check_decision(&format!("{complete}{suffix}")); }
    for input in [
        r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":-1e-400}}"#,
        r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":-2.4703282292062328e-324}}"#,
        r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":1e400}}"#,
        r#"{"seven_day":{"utilization":1e400,"utilization":{"$serde_json::private::RawValue":"42"},"utilization":0.9999999999999999}}"#,
        r#"{"unused":1e400,"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":0.9999999999999999}}"#,
        r#"{"seven_day":{"utilization":{"$serde_json::private::Number":"42"},"utilization":0.9999999999999999}}"#,
        r#"{"seven_day":{"utilization":{"$serde_json::private::RawValue":"42"},"utilization":0.9999999999999999},"five_hour":{"utilization":-1}}"#,
    ] {
        check_decision(input);
        if input.contains("-1e-400") || input.contains("-2.4703282292062328e-324") {
            if let (Ok(before), Ok(after)) = (original(input), usage::parse_usage(input, None)) {
                assert_eq!(before.primary.used.to_bits(), after.primary.used.to_bits(), "{input}");
            }
        }
    }
    // Exercise both sides of the current serde_json limit without bypassing it.
    let mut accepted = 0;
    let mut rejected = 0;
    for depth in 100..140 {
        let nested = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
        let input = format!(r#"{{"seven_day":{{"utilization":[{{"$serde_json::private::RawValue":"42"}},{nested}],"utilization":0.9999999999999999}}}}"#);
        check_decision(&input);
        if let Ok(snapshot) = original(&input) {
            accepted += 1;
            assert_eq!(usage::parse_usage(&input, None).unwrap().primary.used.to_bits(),
                (0.9999999999999999_f64 / 100.0).to_bits(), "depth {depth}");
            assert!(snapshot.primary.used.is_finite());
        } else { rejected += 1; }
    }
    assert!(accepted > 0 && rejected > 0);
    let many = format!(r#"{{"seven_day":{{{}"utilization":0.9999999999999999}}}}"#,
        r#""utilization":{"$serde_json::private::RawValue":"42"},"#.repeat(1000));
    assert_eq!(usage::parse_usage(&many, None).unwrap().primary.used.to_bits(),
        (0.9999999999999999_f64 / 100.0).to_bits());
}

#[cfg(windows)]
#[test]
fn cli_config_path_windows_separator_and_case_equivalence() {
    let data=r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max","configDirectory":"c:\\fixture"}"#;
    assert!(cli::parse_auth_status(data,"C:/fixture").is_ok());
}

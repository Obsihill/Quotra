use chrono::{DateTime, Utc};
use quotra_claude_cli::{
    contains_unattended_dialog, is_ready_prompt, parse_usage_capture,
    screen::{ScreenBuffer, ScreenError},
    MAX_CAPTURE_BYTES,
};
use serde_json::Value;

fn at() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-15T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

#[test]
fn original_csharp_repaint_corpus_and_incremental_boundaries() {
    let cases: Vec<Value> = serde_json::from_str(include_str!("oracle_screen.json")).unwrap();
    assert_eq!(cases.len(), 300);
    let mut mismatches = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let input = case["input"].as_str().unwrap();
        let expected = case["screen"].as_str().unwrap();
        let row = case["row"].as_u64().unwrap() as usize;
        let mut one = ScreenBuffer::new();
        one.push(input).unwrap();
        let actual = one.snapshot().unwrap();
        if actual.0 != expected || actual.1 != row {
            mismatches.push(index);
        }
        // Split at every character boundary, including within CSI/OSC; text is
        // already decoded and this does not test streaming UTF-8 decoding.
        let mut chunks = ScreenBuffer::new();
        for c in input.chars() {
            let mut bytes = [0; 4];
            chunks.push(c.encode_utf8(&mut bytes)).unwrap();
        }
        assert_eq!(chunks.snapshot().unwrap(), actual, "chunking case {index}");
    }
    assert!(
        mismatches.is_empty(),
        "{} of {} C# cases differ: {mismatches:?}",
        mismatches.len(),
        cases.len()
    );

    // This case overwrites stale percentages using cursor movement and erase.
    let mut repaint = ScreenBuffer::new();
    repaint.push(cases[2]["input"].as_str().unwrap()).unwrap();
    let (screen, _) = repaint.snapshot().unwrap();
    let usage = parse_usage_capture(&screen, at()).unwrap();
    assert_eq!((usage.session.used, usage.weekly.used), (0.17, 0.42));
    // The cursor row must survive screen repaint for the separate prompt gate.
    let mut prompt = ScreenBuffer::new();
    prompt.push(cases[3]["input"].as_str().unwrap()).unwrap();
    let (screen, cursor) = prompt.snapshot().unwrap();
    assert!(is_ready_prompt(&screen, cursor));
    assert!(!contains_unattended_dialog(&screen));
}

#[test]
fn unsupported_sequences_are_sticky_and_incomplete_sequences_never_snapshot() {
    for incomplete in ["\x1b", "\x1b[2;", "\x1b]title", "\x1b]title\x1b"] {
        let mut screen = ScreenBuffer::new();
        screen.push(incomplete).unwrap();
        assert_eq!(screen.snapshot(), Err(ScreenError::Incomplete));
    }
    for input in [
        "\x1b[1L",
        "\x1b[?7h",
        "\x1b[2:1H",
        "\x1b]x\x1bX",
        "😀",
        "\x00",
    ] {
        let mut screen = ScreenBuffer::new();
        assert_eq!(screen.push(input), Err(ScreenError::Unsupported));
        assert_eq!(screen.push("safe"), Err(ScreenError::Unsupported));
        assert_eq!(screen.snapshot(), Err(ScreenError::Unsupported));
    }
    let mut split = ScreenBuffer::new();
    split.push("\x1b[2;").unwrap();
    assert_eq!(split.snapshot(), Err(ScreenError::Incomplete));
    split.push("1Hhello").unwrap();
    assert_eq!(split.snapshot().unwrap().1, 1);
}

#[test]
fn cumulative_budget_and_debug_are_bounded_and_redacted() {
    let mut screen = ScreenBuffer::new();
    screen.push(&"a".repeat(MAX_CAPTURE_BYTES)).unwrap();
    assert_eq!(format!("{screen:?}"), "ScreenBuffer([redacted])");
    assert!(screen.snapshot().is_ok());
    assert_eq!(screen.push("x"), Err(ScreenError::TooLarge));
    assert_eq!(screen.snapshot(), Err(ScreenError::TooLarge));
}

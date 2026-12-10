use chrono::{DateTime, Datelike, TimeDelta, Utc};
use regex::Regex;
use std::{collections::HashSet, sync::OnceLock};

pub const MAX_CAPTURE_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub used: f64,
    pub resets_at: Option<DateTime<Utc>>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Usage {
    pub weekly: Window,
    pub session: Window,
    /// Explicitly supplied by caller, never the system clock.
    pub captured_at: DateTime<Utc>,
}

/// Accepts a rendered, complete UTF-8 screen, not arbitrary terminal frames.
/// Returns None for oversized, incomplete or ambiguous captures.
pub fn parse_usage_capture(capture: &str, captured_at: DateTime<Utc>) -> Option<Usage> {
    if capture.len() > MAX_CAPTURE_BYTES {
        return None;
    }
    let text = strip_ansi(capture)?;
    let lines: Vec<String> = text.split('\n').map(normalize).collect();
    let sessions: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| is_session(l).then_some(i))
        .collect();
    let weeks: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| is_week(l).then_some(i))
        .collect();
    if sessions.len() != 1 || weeks.len() != 1 || sessions[0] >= weeks[0] {
        return None;
    }
    Some(Usage {
        session: parse_section(&lines, sessions[0])?,
        weekly: parse_section(&lines, weeks[0])?,
        captured_at,
    })
}
fn parse_section(lines: &[String], start: usize) -> Option<Window> {
    static PERCENT: OnceLock<Regex> = OnceLock::new();
    static RESET: OnceLock<Regex> = OnceLock::new();
    let percent_re = PERCENT.get_or_init(|| {
        // C#'s invariant IgnoreCase does not fold the long-s character (ſ)
        // into ASCII s. Keep only the usage keywords ASCII case-insensitive;
        // Unicode-aware word boundaries and whitespace remain unchanged.
        Regex::new(r"([0-9]{1,3}(?:\.[0-9]{1,2})?)\s*%\s*((?i-u:used|remaining))\b")
            .expect("constant regex")
    });
    let reset_re = RESET.get_or_init(|| Regex::new(r"\b[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}(?::[0-9]{2}(?:\.[0-9]+)?)?(?:Z|[+-][0-9]{2}:[0-9]{2})\b").expect("constant regex"));
    let mut percentages = Vec::new();
    let mut resets = HashSet::new();
    for line in lines.iter().skip(start + 1).take(18) {
        if any_header(line) {
            break;
        }
        let mut matches = 0;
        for m in percent_re.captures_iter(line) {
            let full = m.get(0)?;
            if line[..full.start()]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_numeric() || matches!(c, '.' | '+' | '-'))
            {
                continue;
            }
            matches += 1;
            let number: f64 = m.get(1)?.as_str().parse().ok()?;
            if !number.is_finite() || !(0.0..=100.0).contains(&number) {
                return None;
            }
            percentages.push(if m.get(2)?.as_str().eq_ignore_ascii_case("remaining") {
                100.0 - number
            } else {
                number
            });
        }
        if line.matches('%').count() != matches {
            return None;
        }
        for m in reset_re.find_iter(line) {
            if let Some(reset) = parse_reset(m.as_str()) {
                resets.insert(reset);
            }
        }
    }
    if percentages.len() != 1 {
        return None;
    }
    Some(Window {
        used: percentages[0] / 100.0,
        resets_at: if resets.len() == 1 {
            resets.into_iter().next()
        } else {
            None
        },
    })
}
fn parse_reset(s: &str) -> Option<DateTime<Utc>> {
    // The regex supplies ASCII ISO text. DateTimeOffset has a narrower range
    // than chrono, forbids leap seconds and offsets beyond +/-14:00, and
    // rounds fractional seconds to 100 ns ticks rather than nanoseconds.
    let bytes = s.as_bytes();
    let has_seconds = bytes.get(16) == Some(&b':');
    let time_end = if has_seconds { 19 } else { 16 };
    if has_seconds && bytes.get(17..19)? == b"60" {
        return None;
    }
    let zone_start = s[time_end..].find(['Z', '+', '-'])?.checked_add(time_end)?;
    let zone = &s[zone_start..];
    if zone != "Z" {
        let hours: u32 = zone.get(1..3)?.parse().ok()?;
        let minutes: u32 = zone.get(4..6)?.parse().ok()?;
        if minutes >= 60 || hours > 14 || (hours == 14 && minutes != 0) {
            return None;
        }
    }

    let fraction = &s[time_end..zone_start];
    let mut ticks = 0i64;
    if !fraction.is_empty() {
        // .NET accumulates decimal digits in a double and rounds to even at
        // tick precision; exact decimal half-up rounding differs at ties.
        let mut value = 0.0f64;
        let mut place = 0.1f64;
        for digit in fraction.strip_prefix('.')?.bytes() {
            value += f64::from(digit.checked_sub(b'0')?) * place;
            place *= 0.1;
        }
        ticks = (value * 10_000_000.0).round_ties_even() as i64;
    }

    let adjusted = if has_seconds {
        format!("{}{}", &s[..time_end], zone)
    } else {
        format!("{}:00{}", &s[..time_end], zone)
    };
    let local = DateTime::parse_from_rfc3339(&adjusted)
        .ok()?
        .checked_add_signed(TimeDelta::nanoseconds(ticks * 100))?;
    let utc = local.with_timezone(&Utc);
    if !(1..=9999).contains(&local.year()) || !(1..=9999).contains(&utc.year()) {
        return None;
    }
    Some(utc)
}
fn normalize(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn is_session(s: &str) -> bool {
    s.eq_ignore_ascii_case("Current session")
}
fn is_week(s: &str) -> bool {
    s.eq_ignore_ascii_case("Current week (all models)")
}
fn any_header(s: &str) -> bool {
    let lower = s.to_lowercase();
    is_session(s)
        || [
            "current week",
            "current month",
            "weekly limits",
            "extra usage",
            "usage credits",
            "usage insights",
            "what's contributing",
            "what’s contributing",
            "usage by model",
        ]
        .iter()
        .any(|p| lower.starts_with(p))
        || lower == "insights"
}

/// Recognizes only the original prompt at the supplied cursor row and a
/// matching footer, and does not by itself authorize sending input.
pub fn is_ready_prompt(screen: &str, cursor_row: usize) -> bool {
    if screen.len() > MAX_CAPTURE_BYTES {
        return false;
    }
    let lines: Vec<&str> = screen.split('\n').collect();
    let Some(line) = lines.get(cursor_row) else {
        return false;
    };
    if !matches!(line.trim(), "❯" | ">") {
        return false;
    }
    for line in lines.iter().skip(cursor_row + 1) {
        let footer = normalize(line);
        if footer.is_empty()
            || footer
                .chars()
                .all(|c| c == ' ' || ('\u{2500}'..='\u{257f}').contains(&c))
        {
            continue;
        }
        return footer.to_lowercase().starts_with("? for shortcuts");
    }
    false
}
pub fn contains_unattended_dialog(screen: &str) -> bool {
    if screen.len() > MAX_CAPTURE_BYTES {
        return true;
    }
    let lower = screen.to_lowercase();
    [
        "do you trust",
        "trust this folder",
        "trust the files",
        "press enter to continue",
        "sign in",
        "log in",
        "login required",
        "consent",
        "accept the terms",
        "terms of service",
        "policy approval",
        "managed policy",
        "allow access",
        "approve access",
        "permission required",
        "authentication required",
        "choose an account",
        "select an organization",
    ]
    .iter()
    .any(|s| lower.contains(s))
}

// Unlike the C# StripAnsi quirk for ESC inside OSC, fail closed if the OSC
// has no actual BEL or ESC-backslash terminator.
fn strip_ansi(input: &str) -> Option<String> {
    let mut result = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.next()? {
                '[' => {
                    let mut finished = false;
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            finished = true;
                            break;
                        }
                    }
                    if !finished {
                        return None;
                    }
                }
                ']' => {
                    let mut finished = false;
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            finished = true;
                            break;
                        }
                        if c == '\x1b' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                                finished = true;
                                break;
                            }
                            return None; // do not reinterpret malformed OSC as screen text
                        }
                    }
                    if !finished {
                        return None;
                    }
                }
                _ => {}
            }
        } else if ch == '\r' {
            result.push('\n');
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
        } else if ch == '\n' || ch == '\t' || ch >= ' ' {
            result.push(ch);
        }
    }
    Some(result)
}

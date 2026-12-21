//! Explicit Linux stdio adapter. Never logs settings, paths, input or credentials.
#[cfg(not(target_os = "linux"))]
compile_error!("quotra-linux-statusline is Linux-only");

use quotra_statusline::{MAX_INPUT_BYTES, MAX_SETTINGS_BYTES};
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{json, value::RawValue, Value};
use std::{collections::{BTreeMap, HashSet}, ffi::OsString, fs::{self, OpenOptions}, io::{self, Read, Write}, os::unix::fs::{MetadataExt, OpenOptionsExt}, path::{Component, Path, PathBuf}};

// Recursively reject duplicate names instead of letting a map drop information.
struct Unique;
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Unique;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("unambiguous JSON") }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Unique,E> { Ok(Unique) }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Unique,E> { Ok(Unique) }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Unique,E> { Ok(Unique) }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Unique,E> { Ok(Unique) }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Unique,E> { Ok(Unique) }
            fn visit_string<E: serde::de::Error>(self, _: String) -> Result<Unique,E> { Ok(Unique) }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Unique,E> { Ok(Unique) }
            fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<Unique,A::Error> { while s.next_element::<Unique>()?.is_some() {} Ok(Unique) }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Unique,A::Error> {
                let mut keys = HashSet::new();
                while let Some((key, _)) = m.next_entry::<String, Unique>()? {
                    if !keys.insert(key) { return Err(serde::de::Error::custom("duplicate")); }
                }
                Ok(Unique)
            }
        }
        d.deserialize_any(V)
    }
}

// Preserve each unrelated raw value, including precision and nested whitespace.
fn proposed(original: &[u8], command: &str, install: bool) -> Result<Option<Vec<u8>>, ()> {
    serde_json::from_slice::<Unique>(original).map_err(|_| ())?;
    let mut map: BTreeMap<String, Box<RawValue>> = serde_json::from_slice(original).map_err(|_| ())?;
    let expected = json!({"type":"command", "command":command});
    let existing = map.get("statusLine").map(|raw| serde_json::from_str::<Value>(raw.get()).map_err(|_| ())).transpose()?;
    if install {
        if let Some(value) = existing {
            // Even null is an existing setting: retaining its semantics on uninstall
            // would otherwise require a separately transactional state file.
            return if value == expected { Ok(None) } else { Err(()) };
        }
        let text = serde_json::to_string(&expected).map_err(|_| ())?;
        map.insert("statusLine".into(), RawValue::from_string(text).map_err(|_| ())?);
    } else {
        match existing {
            None => return Ok(None),
            Some(value) if value == expected => { map.remove("statusLine"); },
            Some(_) => return Err(()),
        }
    }
    let mut bytes = serde_json::to_vec_pretty(&map).map_err(|_| ())?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_SETTINGS_BYTES { return Err(()); }
    Ok(Some(bytes))
}

fn shell_quote(s: &str) -> Result<String, ()> {
    if s.is_empty() || s.chars().any(|c| c.is_control()) { return Err(()); }
    Ok(format!("'{}'", s.replace('\'', "'\\''")))
}
fn command(home: &Path) -> Result<String, ()> {
    let exe = std::env::current_exe().map_err(|_| ())?;
    if !exe.is_absolute() { return Err(()); }
    check_dirs(exe.parent().ok_or(())?)?;
    let m = fs::symlink_metadata(&exe).map_err(|_| ())?;
    let uid = unsafe { libc::geteuid() };
    if !m.is_file() || m.file_type().is_symlink() || (m.uid() != uid && m.uid() != 0) || m.nlink() != 1 || m.mode() & 0o022 != 0 || m.mode() & 0o111 == 0 { return Err(()); }
    Ok(format!("{} collect --home {}", shell_quote(exe.to_str().ok_or(())?)?, shell_quote(home.to_str().ok_or(())?)?))
}

// These checks are a trust boundary, not a defense against malicious processes
// running as the same uid, privileged users, or a hostile filesystem.
fn check_dirs(home: &Path) -> Result<(), ()> {
    if !home.is_absolute() || home.components().any(|c| matches!(c, Component::ParentDir)) { return Err(()); }
    let uid = unsafe { libc::geteuid() };
    let mut part = PathBuf::new();
    for c in home.components() {
        part.push(c.as_os_str());
        let m = fs::symlink_metadata(&part).map_err(|_| ())?;
        if !m.is_dir() || m.file_type().is_symlink() || (m.uid() != uid && m.uid() != 0) || m.mode() & 0o022 != 0 { return Err(()); }
    }
    Ok(())
}
fn check_home(home: &Path) -> Result<(), ()> {
    check_dirs(home)?;
    let uid = unsafe { libc::geteuid() };
    let m = fs::symlink_metadata(home).map_err(|_| ())?;
    if m.uid() != uid || m.mode() & 0o077 != 0 { return Err(()); }
    Ok(())
}
fn checked_file(path: &Path, max: u64) -> Result<Option<Vec<u8>>, ()> {
    let mut options = OpenOptions::new();
    options.read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    let mut f = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let meta = f.metadata().map_err(|_| ())?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.nlink() != 1 || meta.mode() & 0o077 != 0 || meta.len() > max { return Err(()); }
    let mut data = Vec::new();
    (&mut f).take(max + 1).read_to_end(&mut data).map_err(|_| ())?;
    if data.len() as u64 > max { return Err(()); }
    let after = f.metadata().map_err(|_| ())?;
    if meta.dev() != after.dev() || meta.ino() != after.ino() || meta.size() != after.size() || meta.mtime() != after.mtime() || meta.mtime_nsec() != after.mtime_nsec() || meta.ctime() != after.ctime() || meta.ctime_nsec() != after.ctime_nsec() { return Err(()); }
    Ok(Some(data))
}
fn settings(home: &Path) -> Result<Option<Vec<u8>>, ()> { checked_file(&home.join("settings.json"), MAX_SETTINGS_BYTES) }
fn prepare(home: &Path, install: bool, print: bool) -> Result<bool, ()> {
    check_home(home)?;
    let original = settings(home)?;
    let proposed = proposed(original.as_deref().unwrap_or(b"{}"), &command(home)?, install)?;
    if print {
        if let Some(bytes) = &proposed { io::stdout().lock().write_all(bytes).map_err(|_| ())?; }
    }
    Ok(proposed.is_some())
}
fn safe_line(line: &str) -> String {
    let mut out = String::new();
    for c in line.chars() {
        let c = if c.is_control() || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}') { ' ' } else { c };
        if out.len() + c.len_utf8() > 512 { break; }
        out.push(c);
    }
    out
}
const COLLECTION_UNAVAILABLE: &str = "statusline: collection unavailable: producer account provenance cannot be verified";

fn render(collection_requested: bool) -> i32 {
    // Never resolve the home or access credentials: the payload does not bind
    // its producer account to any local credential, so publishing is unsafe.
    if collection_requested { eprintln!("{COLLECTION_UNAVAILABLE}"); }
    let mut bytes = Vec::new();
    if io::stdin().lock().take((MAX_INPUT_BYTES + 1) as u64).read_to_end(&mut bytes).is_err() || bytes.len() > MAX_INPUT_BYTES { return 3; }
    let input = match String::from_utf8(bytes) { Ok(s) => s, Err(_) => return 3 };
    let line = match quotra_statusline::display_line(&input) { Ok(s) => safe_line(&s), Err(_) => return 3 };
    if writeln!(io::stdout().lock(), "{line}").is_err() { 5 } else { 0 }
}
fn run(args: Vec<OsString>) -> i32 {
    let Some(action) = args.first().and_then(|s| s.to_str()) else { return 2 };
    if action == "display" && args.len() == 1 { return render(false); }
    if args.len() != 3 || args[1] != "--home" { return 2; }
    if action == "collect" { return render(true); }
    if matches!(action, "install" | "prepare-install") {
        eprintln!("{COLLECTION_UNAVAILABLE}");
        return 4;
    }
    let home = Path::new(&args[2]);
    match action {
        "prepare-uninstall" => match prepare(home, false, true) { Ok(_) => 0, Err(_) => 4 },
        "uninstall" => {
            // Never unlink or replace an existing settings file on a stale check.
            match prepare(home, false, false) { Ok(false) => 0, _ => 4 }
        },
        _ => 2,
    }
}
fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    let code = std::panic::catch_unwind(|| run(std::env::args_os().skip(1).collect())).unwrap_or(70);
    if matches!(code, 2 | 3 | 4 | 70) { eprintln!("statusline: operation unavailable"); }
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn merge_preserves_raw_values_and_refuses_duplicates_or_other_status() {
        let raw = br#"{"nested": [ 123456789012345678901234567890, {"x":0.1234567890123456789} ]}"#;
        let result = proposed(raw, "managed", true).unwrap().unwrap();
        assert!(String::from_utf8_lossy(&result).contains("[ 123456789012345678901234567890, {\"x\":0.1234567890123456789} ]"));
        let removed = proposed(&result, "managed", false).unwrap().unwrap();
        assert!(String::from_utf8_lossy(&removed).contains("[ 123456789012345678901234567890, {\"x\":0.1234567890123456789} ]"));
        for bad in [r#"{"x":1,"x":2}"#, r#"{"x":{"a":1,"a":2}}"#, r#"{"statusLine":null}"#, r#"{"statusLine":{"command":"else"}}"#, "[]", "{"] {
            assert!(proposed(bad.as_bytes(), "managed", true).is_err());
        }
        assert!(proposed(br#"{"statusLine":{"type":"command","command":"managed","padding":3}}"#, "managed", false).is_err());
    }
    #[test]
    fn sample_protocol_checks_fingerprint_freshness_and_expiration_not_producer_identity() {
        use chrono::{Duration, TimeZone, Utc};
        let now = Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap();
        let input = json!({"session_id":"synthetic", "private":"do-not-store", "rate_limits":{
            "five_hour":{"used_percentage":12,"resets_at":now.timestamp()+3600},
            "seven_day":{"used_percentage":42,"resets_at":now.timestamp()+7200}
        }}).to_string();
        let credentials = b"synthetic-credential-A";
        let (_, sample) = quotra_claude::statusline::collect_sample(&input, credentials, None, now).unwrap();
        let sample = sample.to_string();
        assert!(!sample.contains("do-not-store"));
        assert!(quotra_claude::statusline::read_sample(&sample, credentials, now).is_some());
        assert!(quotra_claude::statusline::read_sample(&sample, b"synthetic-credential-B", now).is_none());
        // Negative control: the identical account-less input can be stamped B.
        // Fingerprint matching alone cannot prove which account produced it.
        let (_, wrongly_bound) = quotra_claude::statusline::collect_sample(&input, b"synthetic-credential-B", None, now).unwrap();
        assert!(quotra_claude::statusline::read_sample(&wrongly_bound.to_string(), b"synthetic-credential-B", now).is_some());
        assert!(quotra_claude::statusline::read_sample(&sample, credentials, now + Duration::seconds(121)).is_none());
        assert!(quotra_claude::statusline::read_sample(&sample, credentials, now - Duration::seconds(6)).is_none());
        let mut expired: Value = serde_json::from_str(&sample).unwrap();
        expired["captured_at"] = json!((now + Duration::seconds(7201)).to_rfc3339());
        assert!(quotra_claude::statusline::read_sample(&expired.to_string(), credentials, now + Duration::seconds(7201)).is_none());
        assert!(quotra_claude::statusline::collect_sample(&input, credentials, Some("other"), now).is_err());
    }
    #[test]
    fn quoting_and_terminal_sanitization() {
        assert_eq!(shell_quote("a'b").unwrap(), "'a'\\''b'");
        assert!(shell_quote("bad\nvalue").is_err());
        assert_eq!(safe_line("a\u{1b}b\u{202e}c\u{061c}d"), "a b c d");
        assert!(safe_line(&"é".repeat(400)).len() <= 512);
    }
    #[test]
    fn installs_refused_without_home_resolution() {
        for action in ["install", "prepare-install"] {
            assert_eq!(run(vec![action.into(), "--home".into(), "relative-and-unused".into()]), 4);
        }
    }
}

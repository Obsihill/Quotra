use chrono::{DateTime, Duration, FixedOffset};
use quotra_app_services::{
    history::HistoryStore,
    settings::{SettingsDocument, SettingsStore},
    startup::{StartupRegistration, StartupRegistry},
    AppPaths, ThemeMode, UsageHistory, UsageWindow, WidgetSettings,
};
use serde_json::{json, Value};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    thread,
};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-scratch")
            });
        fs::create_dir_all(&root).unwrap();
        let dir = root.join(format!(
            "quotra-services-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn join(&self, p: &str) -> PathBuf {
        self.0.join(p)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn at(s: &str) -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339(s).unwrap()
}

#[test]
fn paths_and_original_defaults_are_explicit() {
    let s = Scratch::new();
    let paths = AppPaths::from_local_app_data(s.join("local"));
    assert_eq!(paths.settings, s.join("local/Quotra/winui-settings.json"));
    assert_eq!(paths.history, s.join("local/Quotra/usage-history.json"));
    let settings = SettingsStore::new(&paths.settings).load().unwrap().settings;
    assert_eq!(settings, WidgetSettings::default());
    assert!(settings.pinned && settings.always_on_top && settings.acrylic);
    assert_eq!(settings.theme, ThemeMode::Auto);
    assert!(!settings.run_at_startup);
    assert_eq!(
        (settings.corner_radius, settings.left, settings.top),
        (18, None, None)
    );
    assert!(!paths.settings.exists());
}

#[test]
fn settings_read_and_replace_preserves_unknown_json() {
    let s = Scratch::new();
    let path = s.join("nested/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"\xef\xbb\xbf{\"Theme\":\"dArK\",\"Left\":-123,\"Future\":{\"x\":[1,true]},\"theme\":\"other\"}").unwrap();
    let store = SettingsStore::new(&path);
    let mut d = store.load().unwrap();
    assert_eq!(d.settings.theme, ThemeMode::Dark);
    assert_eq!(d.settings.left, Some(-123));
    d.settings.pinned = false;
    store.save(&d).unwrap();
    let json: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(json["Future"], json!({"x":[1,true]}));
    assert_eq!(json["theme"], "other");
    assert_eq!(json["Theme"], "Dark");
    assert_eq!(json["Pinned"], false);
    assert_eq!(store.load().unwrap(), d);
    d.settings.theme = ThemeMode::Light;
    store.save(&d).unwrap();
    assert_eq!(store.load().unwrap(), d);
}

#[test]
fn settings_null_numbers_and_bad_data_do_not_overwrite() {
    assert_eq!(
        SettingsDocument::parse(b"null").unwrap(),
        SettingsDocument::default()
    );
    assert_eq!(
        SettingsDocument::parse(br#"{"Theme":1}"#)
            .unwrap()
            .settings
            .theme,
        ThemeMode::Light
    );
    assert!(SettingsDocument::parse(br#"{"Theme":37}"#).is_err());
    assert!(SettingsDocument::parse(br#"{"Pinned":"false"}"#).is_err());
    let s = Scratch::new();
    let p = s.join("broken.json");
    fs::write(&p, "{broken").unwrap();
    assert!(SettingsStore::new(&p).load().is_err());
    assert_eq!(fs::read(&p).unwrap(), b"{broken");
}

#[test]
fn settings_source_theme_names_and_known_numeric_strings_survive_edit() {
    let cases: &[(&[u8], ThemeMode)] = &[
        (br#"{"Theme":" Dark ","Pinned":false}"#, ThemeMode::Dark),
        (br#"{"Theme":"\tLiGhT\n","Pinned":false}"#, ThemeMode::Light),
        (
            br#"{"Theme":"\u00a0Auto\u00a0","Pinned":false}"#,
            ThemeMode::Auto,
        ),
        (br#"{"Theme":"0","Pinned":false}"#, ThemeMode::Auto),
        (br#"{"Theme":"  1  ","Pinned":false}"#, ThemeMode::Light),
        (br#"{"Theme":"2","Pinned":false}"#, ThemeMode::Dark),
    ];
    let s = Scratch::new();
    let path = s.join("settings.json");
    let store = SettingsStore::new(&path);
    for &(bytes, theme) in cases {
        fs::write(&path, bytes).unwrap();
        let mut document = store.load().unwrap();
        assert_eq!(document.settings.theme, theme);
        assert!(!document.settings.pinned);
        document.settings.acrylic = false;
        store.save(&document).unwrap();
        let saved = store.load().unwrap();
        assert_eq!(saved.settings.theme, theme);
        assert!(!saved.settings.pinned);
        assert!(!saved.settings.acrylic);
    }
    for bytes in [
        br#"{"Theme":"37","Pinned":false}"#.as_slice(),
        br#"{"Theme":"  mystery  "}"#,
    ] {
        fs::write(&path, bytes).unwrap();
        let result = store.load().and_then(|document| store.save(&document));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn settings_distinct_case_and_unknown_fields_remain_distinct() {
    let parsed = SettingsDocument::parse(
        br#"{"Theme":"dArK","theme":"future","Pinned":false,"Future":{"n":1}}"#,
    )
    .unwrap();
    assert_eq!(parsed.settings.theme, ThemeMode::Dark);
    assert!(!parsed.settings.pinned);
    assert_eq!(parsed.extra["theme"], "future");
    assert_eq!(parsed.extra["Future"], json!({"n":1}));
    assert_eq!(
        SettingsDocument::parse(&parsed.to_json().unwrap()).unwrap(),
        parsed
    );
}

#[test]
fn settings_duplicate_keys_fail_closed_without_rewriting() {
    // A map-based parse previously let the last valid value hide bad data.
    let cases: &[&[u8]] = &[
        br#"{"Theme":"future","Theme":"Dark"}"#,
        br#"{"Theme":"Dark","Theme":"future"}"#,
        br#"{"Theme":"Dark","Theme":"Dark"}"#,
        br#"{"Pinned":"invalid","Pinned":true}"#,
        br#"{"Pinned":true,"Pinned":"invalid"}"#,
        br#"{"Theme":"future","Th\u0065me":"Dark"}"#,
        b"\xef\xbb\xbf{\"Pinned\":false,\"Pinned\":true}",
        br#"{"Future":1,"Future":2}"#,
        br#"{"Future":{"nested":1,"nested":2}}"#,
        br#"{"Future":[{"\u0061":1,"a":2}]}"#,
        r#"{"Future":{"\ud83d\ude00":1,"😀":2}}"#.as_bytes(),
    ];
    let s = Scratch::new();
    let path = s.join("settings.json");
    let store = SettingsStore::new(&path);
    for &bytes in cases {
        fs::write(&path, bytes).unwrap();
        let err = store.load().and_then(|doc| store.save(&doc)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{bytes:?}");
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    for (name, value) in [
        ("AlwaysOnTop", "true"),
        ("Pinned", "true"),
        ("Theme", "\"Dark\""),
        ("Acrylic", "true"),
        ("RunAtStartup", "false"),
        ("CornerRadius", "18"),
        ("Left", "null"),
        ("Top", "null"),
    ] {
        let json = format!("{{\"{name}\":{value},\"{name}\":{value}}}");
        assert_eq!(
            SettingsDocument::parse(json.as_bytes()).unwrap_err().kind(),
            io::ErrorKind::InvalidData,
            "{name}"
        );
    }
}

#[test]
fn settings_duplicate_detection_preserves_distinct_unknown_objects() {
    let bytes = br#"{"Theme":"  dArK  ","theme":"future","Future":{"!first":true,"Pinned":1,"a,b":"quote: \" { [ ] }","child":[{"Pinned":2},{"Pinned":3}],"$serde_json::private::Number":"ordinary","$serde_json::private::RawValue":{"q":true}},"Other":{"Pinned":4}}"#;
    let mut doc = SettingsDocument::parse(bytes).unwrap();
    assert_eq!(doc.settings.theme, ThemeMode::Dark);
    assert_eq!(doc.extra["theme"], "future");
    let extras = doc.extra.clone();
    doc.settings.pinned = false;
    let saved = doc.to_json().unwrap();
    let reread = SettingsDocument::parse(&saved).unwrap();
    assert_eq!(reread.extra, extras);
    assert_eq!(reread.settings.theme, ThemeMode::Dark);
    assert!(!reread.settings.pinned);
}

#[test]
fn settings_private_number_name_is_preserved_or_save_fails_closed() {
    let bytes = br#"{"Future":{"z":true,"$serde_json::private::Number":"ordinary"}}"#;
    let s = Scratch::new();
    let path = s.join("settings.json");
    fs::write(&path, bytes).unwrap();
    let store = SettingsStore::new(&path);
    let doc = store.load().unwrap();

    // Under arbitrary_precision the sorted nested map may be interpreted as a
    // private numeric representation; without it this is an ordinary name.
    let serialized_future = serde_json::to_vec(&doc.extra["Future"]).unwrap();
    let future_roundtrips = serde_json::from_slice::<Value>(&serialized_future)
        .is_ok_and(|parsed| parsed == doc.extra["Future"]);
    let result = store.save(&doc);
    if future_roundtrips {
        result.unwrap();
        assert_eq!(store.load().unwrap().extra, doc.extra);
    } else {
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn settings_private_first_keys_do_not_silently_change_unknown_values() {
    for bytes in [
        br#"{"Future":{"$serde_json::private::Number":"123"}}"#.as_slice(),
        br#"{"Future":{"$serde_json::private::RawValue":"null"}}"#,
    ] {
        let parsed: Value = serde_json::from_slice(bytes).unwrap();
        let result = SettingsDocument::parse(bytes);
        if parsed["Future"].is_object() {
            assert_eq!(result.unwrap().extra["Future"], parsed["Future"]);
        } else {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
    }
}

#[test]
fn settings_valid_theme_numbers_and_malformed_prefixes() {
    for (number, theme) in [
        (0, ThemeMode::Auto),
        (1, ThemeMode::Light),
        (2, ThemeMode::Dark),
    ] {
        let json = format!("{{\"Theme\":{number},\"Future\":{{\"x\":[1,2,3]}}}}");
        let doc = SettingsDocument::parse(json.as_bytes()).unwrap();
        assert_eq!(doc.settings.theme, theme);
        assert_eq!(doc.extra["Future"], json!({"x":[1,2,3]}));
    }

    let valid = br#"{"Future":{"esc":"\\\"","items":[1,{"x":true}]},"Theme":"Dark"}"#;
    assert!(SettingsDocument::parse(valid).is_ok());
    for end in 0..valid.len() {
        let prefix = &valid[..end];
        if serde_json::from_slice::<Value>(prefix).is_err() {
            assert_eq!(
                SettingsDocument::parse(prefix).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
    for invalid in [
        br#"{"Theme":"Dark"} trailing"#.as_slice(),
        br#"{"Future":{"a":1,"a":2},"Theme":"Dark"} null"#,
        b"{\"Future\":\"\xff\"}",
    ] {
        assert_eq!(
            SettingsDocument::parse(invalid).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}

#[test]
fn settings_nested_duplicate_detection_respects_serde_depth() {
    let open = "{\"n\":".repeat(120);
    let close = "}".repeat(120);
    let unique = format!("{{\"Future\":{open}{{\"x\":1}}{close}}}");
    let doc = SettingsDocument::parse(unique.as_bytes()).unwrap();
    assert_eq!(
        SettingsDocument::parse(&doc.to_json().unwrap()).unwrap(),
        doc
    );
    let duplicate = format!("{{\"Future\":{open}{{\"x\":1,\"x\":2}}{close}}}");
    assert_eq!(
        SettingsDocument::parse(duplicate.as_bytes())
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn history_source_format_load_sort_clamp_round_and_replace() {
    let s = Scratch::new();
    let path = s.join("history.json");
    fs::write(&path, r#"{"codex|Primary":[{"at":"2026-01-01T09:20:00+09:00","used":1.3},{"at":"2026-01-01T09:10:00+09:00","used":0.1234567}],"unknown|Future":[],"codex|Secondary":[]}"#).unwrap();
    let store = HistoryStore::new(&path);
    let history = store.load().unwrap();
    let points = history.points("codex", UsageWindow::Primary);
    assert_eq!(points.len(), 2);
    assert_eq!(points[0].used, 0.1234567);
    assert_eq!(points[1].used, 1.0);
    // Duplicates and older points are ignored by the shared history.
    history.record("codex", UsageWindow::Primary, 0.3, points[1].at);
    assert_eq!(history.total_samples(), 2);
    store.save(&history).unwrap();
    let json: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(json["codex|Primary"][0]["used"], json!(0.1235));
    assert_eq!(json["unknown|Future"], json!([]));
    assert_eq!(store.load().unwrap().total_samples(), 2);
    history.record(
        "codex",
        UsageWindow::Primary,
        0.8,
        points[1].at + Duration::minutes(10),
    );
    store.save(&history).unwrap();
    assert_eq!(store.load().unwrap().total_samples(), 3);
}

#[test]
fn history_missing_invalid_and_failed_save_leave_old_bytes() {
    let s = Scratch::new();
    let p = s.join("history.json");
    let store = HistoryStore::new(&p);
    assert_eq!(store.load().unwrap().total_samples(), 0);
    fs::write(&p, b"not json").unwrap();
    assert!(store.load().is_err());
    let bad = UsageHistory::new();
    bad.record(
        "x",
        UsageWindow::Primary,
        f64::NAN,
        at("2026-01-01T00:00:00Z"),
    );
    assert!(store.save(&bad).is_err());
    assert_eq!(fs::read(&p).unwrap(), b"not json");
    assert_eq!(fs::read_dir(&s.0).unwrap().count(), 1);
}

#[test]
fn history_cap_and_retention_match_core() {
    let h = UsageHistory::new();
    let start = at("2026-01-01T00:00:00Z");
    for n in 0..1010 {
        h.record("x", UsageWindow::Primary, 0.4, start + Duration::minutes(n));
    }
    assert_eq!(h.total_samples(), 1008);
    h.prune(start + Duration::days(8));
    assert_eq!(h.total_samples(), 0);
}

#[derive(Default)]
struct Fake {
    value: Mutex<Option<OsString>>,
    fail: bool,
}
impl StartupRegistry for Fake {
    fn read(&self) -> io::Result<Option<OsString>> {
        Ok(self.value.lock().unwrap().clone())
    }
    fn write(&self, value: &OsStr) -> io::Result<()> {
        if self.fail {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "test"));
        }
        *self.value.lock().unwrap() = Some(value.to_os_string());
        Ok(())
    }
    fn delete(&self) -> io::Result<()> {
        if self.fail {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "test"));
        }
        *self.value.lock().unwrap() = None;
        Ok(())
    }
}
#[test]
fn startup_fake_quotes_idempotent_disable_and_failure() {
    let s = Scratch::new();
    let executable = s.join("Quotra App.exe");
    assert!(executable.is_absolute());
    let service = StartupRegistration::new(Fake::default());
    service.set_enabled(false, None).unwrap();
    service.set_enabled(true, Some(&executable)).unwrap();
    let mut expected = OsString::from("\"");
    expected.push(executable.as_os_str());
    expected.push("\"");
    assert_eq!(service.command().unwrap(), Some(expected));
    service.set_enabled(false, None).unwrap();
    service.set_enabled(false, None).unwrap();
    assert_eq!(service.command().unwrap(), None);
    assert!(service
        .set_enabled(true, Some(Path::new("relative.exe")))
        .is_err());
    assert!(service.set_enabled(true, None).is_err());
    let failure = StartupRegistration::new(Fake {
        fail: true,
        ..Default::default()
    });
    assert_eq!(
        failure
            .set_enabled(true, Some(&executable))
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(failure.set_enabled(false, None).is_err());
    assert_eq!(failure.command().unwrap(), None);
}

#[test]
fn rename_failure_does_not_remove_existing_target_and_cleans_staging() {
    let s = Scratch::new();
    let target = s.join("existing-directory");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("sentinel"), b"untouched").unwrap();
    let store = SettingsStore::new(&target);
    assert!(store.save(&SettingsDocument::default()).is_err());
    assert_eq!(fs::read(target.join("sentinel")).unwrap(), b"untouched");
    assert_eq!(fs::read_dir(&s.0).unwrap().count(), 1);
}

#[test]
fn concurrent_replacements_are_complete_and_no_staging_remains() {
    let s = Scratch::new();
    let path = s.join("settings.json");
    let mut jobs = Vec::new();
    for n in 0..6 {
        let path = path.clone();
        jobs.push(thread::spawn(move || {
            let store = SettingsStore::new(path);
            let mut d = SettingsDocument::default();
            d.settings.corner_radius = n;
            for _ in 0..10 {
                store.save(&d).unwrap();
            }
        }));
    }
    for job in jobs {
        job.join().unwrap();
    }
    let final_settings = SettingsStore::new(&path).load().unwrap();
    assert!((0..6).contains(&final_settings.settings.corner_radius));
    assert_eq!(fs::read_dir(&s.0).unwrap().count(), 1);
}

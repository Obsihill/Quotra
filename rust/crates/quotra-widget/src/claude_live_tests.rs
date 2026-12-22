//! Exercise the production Claude discovery, coordinator and bar model in a
//! relocated process. Never change the test runner's own Claude environment.
use super::*;
use quotra_runtime::Event;
use serde_json::json;
use std::{fs, process::Command};

#[test]
fn desktop_only_discovers_refreshes_and_disconnects_without_code() {
    use crate::claude_desktop::{
        self,
        tests::{fixture, ORG},
    };
    const CHILD: &str = "QUOTRA_ISOLATED_DESKTOP_TEST";
    let exe = std::env::current_exe().unwrap();
    if std::env::var_os(CHILD).is_none() {
        let dir = std::env::temp_dir().join(format!("Quotra desktop {}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let probe = dir.join("probe.exe");
        fs::copy(&exe, &probe).unwrap();
        let output = Command::new(probe)
            .args(["--exact", "dock::claude_live_tests::desktop_only_discovers_refreshes_and_disconnects_without_code"])
            .env(CHILD, "1")
            .env("USERPROFILE", &dir)
            .env("APPDATA", dir.join("roaming"))
            .env("LOCALAPPDATA", dir.join("local"))
            .env("CLAUDE_CONFIG_DIR", dir.join("no-cli"))
            .env("PATH", "")
            .output()
            .unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let dir = exe.parent().unwrap();
    assert_eq!(std::env::var_os("APPDATA").unwrap(), dir.join("roaming"));
    assert_eq!(std::env::var_os("LOCALAPPDATA").unwrap(), dir.join("local"));
    assert_eq!(
        std::env::var_os("CLAUDE_CONFIG_DIR").unwrap(),
        dir.join("no-cli")
    );
    let catalog = crate::catalog()
        .unwrap()
        .into_iter()
        .filter(|e| e.id == "claude")
        .collect();
    let (mut runtime, _, _, _) = crate::sources::coordinator(
        catalog,
        true,
        false,
        false,
        crate::persistence::fresh_history(),
    )
    .unwrap();
    let events = runtime.subscribe();
    let poll = || {
        runtime.request_refresh().unwrap();
        runtime.tick();
        let Event::StateChanged(state) = events.recv_timeout(Duration::from_secs(10)).unwrap()
        else {
            panic!("expected provider state")
        };
        state.providers.into_iter().next().unwrap()
    };
    let missing = poll();
    assert!(!has_visible_quota(&missing, Utc::now()));
    assert!(claude_status(&missing).contains("설정 → 사용량"));
    let now = Utc::now();
    let cache = dir.join("roaming/Claude/Cache/Cache_Data");
    fs::create_dir_all(&cache).unwrap();
    let path = cache.join("1234567890abcdef_0");
    let mut history = LiveHistory::default();
    for (age, used, expected) in [(70, 16, "84%"), (2, 18, "82%")] {
        let at = now - chrono::Duration::seconds(age);
        let data = fixture(ORG, at, used);
        fs::write(&path, &data).unwrap();
        let state = poll();
        assert!(has_visible_quota(&state, now));
        assert!(claude_status(&state).contains("데스크톱"));
        assert_eq!(
            state.updated_at.unwrap().timestamp_micros(),
            at.timestamp_micros()
        );
        assert_eq!(state.history_key, None);
        history.observe(&state);
        assert!(history.windows.is_empty());
        let view = provider_view(&state, Some(&history), now, false);
        assert_eq!(percent_text(view.session), expected);
        assert_eq!(percent_text(view.weekly), "60%");
        let reading = view.desktop.unwrap();
        assert_eq!(Some(reading.captured_at), state.updated_at);
        assert_eq!(
            reading.rows(now)[2].1,
            if age > 60 { "1분 전" } else { "방금" }
        );
        assert_eq!(
            reading.rows(now)[0].1,
            if age > 60 {
                "1시간 59분 후"
            } else {
                "2시간 후"
            }
        );
        assert_eq!(
            reading.rows(now)[1].1,
            if age > 60 {
                "2일 23시간 59분 후"
            } else {
                "3일 후"
            }
        );
        assert!(provider_view(&state, None, now + chrono::Duration::minutes(3), false).last_known);
        assert!(!view.statusline);
        assert!(!has_visible_quota(&state, now + claude_desktop::MAX_AGE));
        assert_eq!(poll().updated_at, state.updated_at);
        assert_eq!(fs::read(&path).unwrap(), data);
    }
    let package = dir.join("local/Packages/Claude_pzs8sxrjxfjjc/LocalCache/Roaming/Claude/Partitions/app/Cache/Cache_Data");
    fs::create_dir_all(&package).unwrap();
    let second = package.join("a234567890abcdef_0");
    let mut bytes = fixture("00000000-0000-4000-8000-000000000002", now, 50);
    fs::write(&second, &bytes).unwrap();
    let ambiguous = poll();
    assert!(!has_visible_quota(&ambiguous, now));
    assert_eq!(ambiguous.note, claude_desktop::AMBIGUOUS);
    fs::remove_file(&path).unwrap();
    assert_eq!(
        percent_text(provider_view(&poll(), None, now, false).session),
        "50%"
    );
    bytes[200] ^= 1;
    fs::write(&second, &bytes).unwrap();
    assert!(!has_visible_quota(&poll(), now));
    fs::write(&second, &bytes[..160]).unwrap();
    assert!(!has_visible_quota(&poll(), now));
    fs::remove_file(&second).unwrap();
    assert!(!has_visible_quota(&poll(), now));
    assert!(!dir.join("no-cli").exists());

    // An expired Code login might belong to someone else. Never substitute
    // Desktop data when Code has a login, even if that login cannot be used.
    let code = dir.join("no-cli");
    fs::create_dir(&code).unwrap();
    fs::write(
        code.join(".credentials.json"),
        r#"{"claudeAiOauth":{"accessToken":"synthetic-offline","expiresAt":1}}"#,
    )
    .unwrap();
    fs::write(&path, fixture(ORG, now, 16)).unwrap();
    assert!(!has_visible_quota(&poll(), now));
    fs::remove_file(code.join(".credentials.json")).unwrap();
    assert!(has_visible_quota(&poll(), now));
    assert!(!code.join("settings.json").exists());
    runtime.shutdown();
}

#[test]
fn late_claude_login_and_rotation_update_the_bar() {
    const CHILD: &str = "QUOTRA_ISOLATED_CLAUDE_TEST";
    let exe = std::env::current_exe().unwrap();
    if std::env::var_os(CHILD).is_none() {
        let dir = std::path::PathBuf::from(std::env::var_os("TMPDIR").unwrap())
            .join(format!("Quotra Claude test {}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let probe = dir.join("probe.exe");
        fs::copy(&exe, &probe).unwrap();
        for helper in ["claude-statusline.ps1", "quotra-statusline-cli.exe"] {
            fs::write(dir.join(helper), b"unused").unwrap();
        }
        let output = Command::new(probe)
            .args([
                "--exact",
                "dock::claude_live_tests::late_claude_login_and_rotation_update_the_bar",
            ])
            .env(CHILD, "1")
            .env("APPDATA", dir.join("roaming"))
            .env("LOCALAPPDATA", dir.join("local"))
            .env("CLAUDE_CONFIG_DIR", dir.join("test-profile"))
            .output()
            .unwrap();
        fs::remove_dir_all(dir).unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
        return;
    }
    let home = exe.parent().unwrap().join("test-profile");
    assert_eq!(
        Some(home.as_os_str()),
        std::env::var_os("CLAUDE_CONFIG_DIR").as_deref()
    );
    fs::create_dir(&home).unwrap();
    let catalog = crate::catalog()
        .unwrap()
        .into_iter()
        .filter(|e| e.id == "claude")
        .collect();
    let (mut runtime, _, _, _) = crate::sources::coordinator(
        catalog,
        true,
        false,
        false,
        crate::persistence::fresh_history(),
    )
    .unwrap();
    let events = runtime.subscribe();
    let poll = || {
        runtime.request_refresh().unwrap();
        runtime.tick();
        let Event::StateChanged(state) = events.recv_timeout(Duration::from_secs(10)).unwrap()
        else {
            panic!("expected provider state");
        };
        state.providers.into_iter().next().unwrap()
    };
    let bridge = quotra_statusline::bundled_bridge(&home, exe.parent().unwrap()).unwrap();
    let missing = poll();
    assert!(!has_visible_quota(&missing, Utc::now()));
    assert!(claude_status(&missing).contains("로그인"));
    assert!(!home.join("settings.json").exists());
    let credentials = home.join(".credentials.json");
    let write_login = |expiry| {
        // Already expired, so even a missing sample cannot cause an HTTP request.
        fs::write(
            &credentials,
            json!({"claudeAiOauth":{
                "accessToken":"synthetic-offline", "expiresAt":expiry
            }})
            .to_string(),
        )
        .unwrap();
    };
    write_login(1);
    assert!(!has_visible_quota(&poll(), Utc::now()));
    assert!(bridge.is_installed().unwrap());
    let now = Utc::now();
    let mut history = LiveHistory::default();
    let mut key = None;
    for (seconds, used, expected) in [(60, 16, "84%"), (0, 18, "82%")] {
        if seconds == 0 {
            write_login(2);
        }
        bridge
            .collect(
                &json!({"session_id":"offline","rate_limits":{
                    "five_hour":{"used_percentage":used,"resets_at":now.timestamp()+7200},
                    "seven_day":{"used_percentage":40,"resets_at":now.timestamp()+86400}
                }})
                .to_string(),
                now - chrono::Duration::seconds(seconds),
            )
            .unwrap();
        let state = poll();
        assert!(has_visible_quota(&state, now));
        history.observe(&state);
        let view = provider_view(&state, Some(&history), now, false);
        assert_eq!(percent_text(view.session), expected);
        assert_eq!(percent_text(view.weekly), "60%");
        assert!(view.statusline && !view.last_known);
        if seconds == 0 {
            assert_eq!(state.history_key, key);
            assert!(matches!(view.depletion, Depletion::Estimate { .. }));
        }
        key = state.history_key;
    }
    fs::remove_file(credentials).unwrap();
    assert!(!has_visible_quota(&poll(), now));
    runtime.shutdown();
}

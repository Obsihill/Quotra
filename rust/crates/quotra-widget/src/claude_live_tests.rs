//! Exercise the production Claude discovery, coordinator and bar model in a
//! relocated process. Never change the test runner's own Claude environment.
use super::*;
use quotra_runtime::Event;
use serde_json::json;
use std::{fs, process::Command};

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

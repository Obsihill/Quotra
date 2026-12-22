#[cfg(test)]
mod cases {
    use crate::*;
    use chrono::{Duration, TimeZone};
    use serde_json::json;

    // Never discover the real Claude home. Each case creates a unique synthetic
    // home under an explicit scratch root or the crate's target/test-scratch.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let root = std::env::var_os("QUOTRA_TEST_SCRATCH_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-scratch")
                });
            assert!(root.is_absolute());
            fs::create_dir_all(&root).unwrap();
            let path = root.join(format!(
                "quotra-statusline-test-{}",
                uuid::Uuid::new_v4().simple()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn bridge(&self) -> Bridge {
            Bridge::new(self.0.join("claude"), "\"test.exe\" --claude-statusline").unwrap()
        }
        fn home(&self) -> PathBuf {
            self.0.join("claude")
        }
        fn make_home(&self) {
            fs::create_dir(self.home()).unwrap();
        }
        fn settings(&self) -> PathBuf {
            self.home().join("settings.json")
        }
        fn credentials(&self) -> PathBuf {
            self.home().join(".credentials.json")
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap()
    }
    fn input(id: &str) -> String {
        json!({"session_id": id, "model": {"display_name":"Test model"},
            "private": "must-not-persist", "rate_limits": {
              "five_hour": {"used_percentage": 30.0, "resets_at": now().timestamp()+3600, "secret":"no"},
              "seven_day": {"used_percentage": 50, "resets_at": now().timestamp()+7200}}}).to_string()
    }
    fn sample(s: &Scratch) -> PathBuf {
        s.home().join("quotra/statusline-usage.json")
    }
    fn seed(s: &Scratch) {
        s.make_home();
        fs::write(s.credentials(), b"synthetic-test-login-A").unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn auto_registration_waits_for_login_preserves_custom_settings_and_respects_removal() {
        let s = Scratch::new();
        let bridge = s.bridge();
        assert_eq!(bridge.register_if_signed_in(), Ok(Registration::NoLogin));
        assert!(!s.home().exists());
        s.make_home();
        fs::write(s.credentials(), r#"{"claudeAiOauth":{"accessToken":"fake"}}"#).unwrap();
        for (settings, result) in [
            (r#"{"statusLine":{"command":"my-line"}}"#, Ok(Registration::Custom)),
            (r#"{"disableAllHooks":true}"#, Ok(Registration::Disabled)),
            ("{", Err(Error::InvalidSettings)),
        ] {
            fs::write(s.settings(), settings).unwrap();
            assert_eq!(bridge.register_if_signed_in(), result);
            assert_eq!(fs::read_to_string(s.settings()).unwrap(), settings);
        }
        let original = r#"{"keep":123456789012345678901234}"#;
        fs::write(s.settings(), original).unwrap();
        assert_eq!(bridge.register_if_signed_in(), Ok(Registration::Ready));
        assert!(bridge.is_installed().unwrap());
        let installed = fs::read_to_string(s.settings()).unwrap();
        assert!(installed.contains("123456789012345678901234"));
        assert_eq!(bridge.register_if_signed_in(), Ok(Registration::Ready));
        assert_eq!(fs::read_to_string(s.settings()).unwrap(), installed);
        fs::write(s.settings(), original).unwrap();
        assert_eq!(bridge.register_if_signed_in(), Ok(Registration::Disabled));
        assert_eq!(fs::read_to_string(s.settings()).unwrap(), original);
    }

    #[cfg(windows)]
    #[test]
    fn uninstall_cleans_up_only_the_bundled_auto_registration() {
        let s = Scratch::new();
        s.make_home();
        fs::write(s.credentials(), r#"{"claudeAiOauth":{"accessToken":"fake"}}"#).unwrap();
        let app = s.0.join("Quotra Test");
        fs::create_dir(&app).unwrap();
        assert!(bundled_bridge(&s.home(), &app).is_err());
        fs::write(app.join("claude-statusline.ps1"), "").unwrap();
        fs::write(app.join("quotra-statusline-cli.exe"), "").unwrap();
        let b = bundled_bridge(&s.home(), &app).unwrap();
        assert!(b.command.ends_with("\"") && b.command.contains("Quotra Test/claude-statusline.ps1"));
        assert_eq!(b.register_if_signed_in(), Ok(Registration::Ready));
        assert_eq!(b.remove_auto(), Ok(Change::Updated));
        assert!(!b.is_installed().unwrap());
        b.install().unwrap();
        assert_eq!(b.remove_auto(), Ok(Change::Unchanged));
        assert!(b.is_installed().unwrap());
        b.remove().unwrap();
        assert_eq!(b.register_if_signed_in(), Ok(Registration::Ready));
        fs::write(s.settings(), r#"{"statusLine":{"command":"custom"}}"#).unwrap();
        assert_eq!(b.remove_auto(), Ok(Change::Unchanged));
        assert!(fs::read_to_string(s.settings()).unwrap().contains("custom"));
    }

    #[test]
    fn existing_session_survives_expiry_change_but_not_an_unknown_login() {
        let s = Scratch::new();
        s.make_home();
        let b = s.bridge();
        let login = r#"{"claudeAiOauth":{"accessToken":"first","expiresAt":123456}}"#;
        fs::write(s.credentials(), login).unwrap();
        let dir = s.home().join("quotra");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("session-session.txt"), fingerprint(login.as_bytes())).unwrap();
        let line = input("session");
        b.collect(&line, now()).unwrap();
        fs::write(s.credentials(), login.replace("123456", "234567")).unwrap();
        assert!(b.read(now()).unwrap().is_none());
        b.collect(&line, now()).unwrap();
        assert!(b.read(now()).unwrap().is_some());
        fs::write(s.credentials(), login.replace("first", "other")).unwrap();
        assert_eq!(b.collect(&line, now()), Err(Error::Changed));
        assert!(b.read_cached(now()).unwrap().is_none());
    }

    #[test]
    fn default_account_and_org_survive_token_rotation_but_isolate_other_logins() {
        let s = Scratch::new();
        let home = s.0.join(".claude");
        fs::create_dir(&home).unwrap();
        let b = Bridge::new(&home, "test").unwrap();
        let config = s.0.join(".claude.json");
        let account = "5ce221e9-b7f9-4403-b7ed-a92d45da649e";
        let org = "c8a631a1-0103-4365-8052-b790ffe73acd";
        let owner = json!({"oauthAccount": {"accountUuid": account, "organizationUuid": org}}).to_string();
        fs::write(&config, &owner).unwrap();
        let credentials = home.join(".credentials.json");
        for token in ["first", "second"] {
            fs::write(&credentials, json!({"claudeAiOauth":{"accessToken":token}}).to_string()).unwrap();
            assert!(b.read(now()).unwrap().is_none());
            b.collect(&input("same"), now()).unwrap();
            assert!(b.read(now()).unwrap().is_some());
        }
        let stored = fs::read_to_string(home.join("quotra/statusline-usage.json")).unwrap();
        assert!(!stored.contains(account) && !stored.contains(org) && !stored.contains("second"));
        for id in [org, account] {
            fs::write(&config, owner.replace(id, &uuid::Uuid::new_v4().to_string())).unwrap();
            assert!(b.read_cached(now()).unwrap().is_none());
            assert_eq!(b.collect(&input("same"), now()), Err(Error::Changed));
        }
        b.collect(&input("other"), now()).unwrap();
        assert!(b.read(now()).unwrap().is_some());
    }

    #[test]
    #[cfg(windows)]
    fn install_existing_preserves_other_fields_and_remove_is_idempotent() {
        let s = Scratch::new();
        s.make_home();
        fs::write(
            s.settings(),
            br#"{"theme":"dark","nested":{"x":2},"statusLine":null}"#,
        )
        .unwrap();
        let bridge = s.bridge();
        assert_eq!(bridge.is_installed(), Ok(false));
        assert_eq!(bridge.install(), Ok(Change::Updated));
        assert_eq!(bridge.install(), Ok(Change::Unchanged));
        let result: Value = serde_json::from_slice(&fs::read(s.settings()).unwrap()).unwrap();
        assert_eq!(result["theme"], "dark");
        assert_eq!(result["nested"]["x"], 2);
        assert_eq!(
            result["statusLine"]["command"],
            "\"test.exe\" --claude-statusline"
        );
        assert_eq!(bridge.is_installed(), Ok(true));
        assert_eq!(bridge.remove(), Ok(Change::Updated));
        assert_eq!(bridge.remove(), Ok(Change::Unchanged));
        let result: Value = serde_json::from_slice(&fs::read(s.settings()).unwrap()).unwrap();
        assert!(result.get("statusLine").is_none());
        assert_eq!(result["nested"]["x"], 2);
    }
    #[test]
    #[cfg(windows)]
    fn unrelated_values_preserve_exact_json_numbers() {
        let s = Scratch::new();
        s.make_home();
        let nested = r#"[ 123456789012345678901234567890, { "z" : 0.1234567890123456789012345 } ]"#;
        fs::write(s.settings(), format!(r#"{{"unrelated":{nested}}}"#)).unwrap();
        let b = s.bridge();
        assert_eq!(b.install(), Ok(Change::Updated));
        assert!(fs::read_to_string(s.settings()).unwrap().contains(nested));
        assert_eq!(b.remove(), Ok(Change::Updated));
        assert!(fs::read_to_string(s.settings()).unwrap().contains(nested));
    }
    #[test]
    fn install_missing_and_refuse_unrelated_or_malformed() {
        let s = Scratch::new();
        let b = s.bridge();
        assert_eq!(b.remove(), Ok(Change::Unchanged));
        assert!(!s.home().exists());
        assert_eq!(b.install(), Ok(Change::Updated));
        assert!(b.is_installed().unwrap());
        for old in [
            r#"{"statusLine":{"type":"command","command":"someone else"},"other":42}"#,
            r#"{"statusLine":false}"#,
        ] {
            fs::write(s.settings(), old).unwrap();
            assert_eq!(b.install(), Err(Error::UnrelatedStatusline));
            assert_eq!(b.remove(), Ok(Change::Unchanged));
            assert_eq!(fs::read_to_string(s.settings()).unwrap(), old);
        }
        for old in [
            "{",
            "[]",
            "null",
            r#"{"x":1,"x":2}"#,
            r#"{"nested":{"x":1,"x":2}}"#,
        ] {
            fs::write(s.settings(), old).unwrap();
            assert_eq!(b.install(), Err(Error::InvalidSettings));
            assert_eq!(fs::read_to_string(s.settings()).unwrap(), old);
        }
    }
    #[test]
    #[cfg(windows)]
    fn detects_changed_and_newly_created_settings_before_commit() {
        let s = Scratch::new();
        s.make_home();
        let b = s.bridge();
        let p = s.settings();
        fs::write(&p, br#"{"theme":"old"}"#).unwrap();
        assert_eq!(
            b.update(true, || fs::write(&p, br#"{"theme":"new"}"#).unwrap()),
            Err(Error::Changed)
        );
        assert_eq!(fs::read(&p).unwrap(), br#"{"theme":"new"}"#);
        fs::remove_file(&p).unwrap();
        assert_eq!(
            b.update(true, || fs::write(&p, br#"{"external":true}"#).unwrap()),
            Err(Error::Changed)
        );
        assert_eq!(fs::read(&p).unwrap(), br#"{"external":true}"#);
        assert!(!fs::read_dir(s.home()).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")));
    }
    #[test]
    fn separate_lock_serializes_our_writers() {
        let s = Scratch::new();
        s.make_home();
        let a = lock(&s.home()).unwrap();
        assert!(matches!(s.bridge().install(), Err(Error::Busy)));
        drop(a);
        assert_eq!(s.bridge().install(), Ok(Change::Updated));
    }
    #[test]
    fn collection_round_trip_and_binding_account_change() {
        let s = Scratch::new();
        seed(&s);
        let b = s.bridge();
        let line = input("session_1");
        assert_eq!(
            display_line(&line).unwrap(),
            "Test model | 5h: 30% | 7d: 50%"
        );
        b.collect(&line, now()).unwrap();
        let raw = fs::read_to_string(sample(&s)).unwrap();
        assert!(!raw.contains("must-not-persist"));
        assert!(!raw.contains("secret"));
        assert!(!raw.contains("synthetic-test-login"));
        let snapshot = b.read(now()).unwrap().unwrap();
        assert_eq!(snapshot.primary.used, 0.5);
        assert_eq!(snapshot.secondary.unwrap().used, 0.3);
        assert!(snapshot.history_key.ends_with("weekly"));
        assert!(b.read(now() + Duration::seconds(121)).unwrap().is_none());
        assert!(b.read(now() - Duration::seconds(6)).unwrap().is_none());
        fs::write(s.credentials(), b"synthetic-test-login-B").unwrap();
        assert!(b.read(now()).unwrap().is_none());
        assert_eq!(b.collect(&line, now()), Err(Error::Changed));
        assert_eq!(fs::read_to_string(sample(&s)).unwrap(), raw);
        b.collect(&input("session_2"), now()).unwrap();
        assert!(b.read(now()).unwrap().is_some());
    }
    #[test]
    fn login_change_during_collection_never_publishes() {
        let s = Scratch::new();
        seed(&s);
        let b = s.bridge();
        let p = s.credentials();
        assert_eq!(
            b.collect_inner(&input("race"), now(), || fs::write(
                &p,
                b"synthetic-test-login-B"
            )
            .unwrap()),
            Err(Error::Changed)
        );
        assert!(!sample(&s).exists());
        assert!(!fs::read_dir(s.home().join("quotra")).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")));
    }
    #[test]
    fn quota_validation_and_limits() {
        let s = Scratch::new();
        seed(&s);
        let b = s.bridge();
        assert_eq!(b.collect(&input("../bad"), now()), Err(Error::InvalidInput));
        assert!(!s.home().join("quotra").exists());
        assert_eq!(
            b.collect(&"x".repeat(MAX_INPUT_BYTES + 1), now()),
            Err(Error::TooLarge)
        );
        b.collect(&input("valid"), now()).unwrap();
        let original = fs::read_to_string(sample(&s)).unwrap();
        let mut data: Value = serde_json::from_str(&original).unwrap();
        for invalid in [json!(-1), json!(101), json!("no")] {
            data["five_hour"]["used_percentage"] = invalid;
            data["seven_day"]["resets_at"] = json!(now().timestamp());
            fs::write(sample(&s), data.to_string()).unwrap();
            assert!(b.read(now()).unwrap().is_none());
        }
        fs::write(sample(&s), vec![b' '; MAX_SAMPLE_BYTES as usize + 1]).unwrap();
        assert!(b.read(now()).unwrap().is_none());
        fs::write(
            s.credentials(),
            vec![b'a'; MAX_CREDENTIAL_BYTES as usize + 1],
        )
        .unwrap();
        assert_eq!(b.collect(&input("new"), now()), Err(Error::TooLarge));
        fs::write(s.settings(), vec![b'a'; MAX_SETTINGS_BYTES as usize + 1]).unwrap();
        assert_eq!(b.install(), Err(Error::TooLarge));
    }
    #[test]
    fn binding_is_immutable_and_non_regular_destinations_rejected() {
        let s = Scratch::new();
        seed(&s);
        let b = s.bridge();
        fs::create_dir(s.home().join("quotra")).unwrap();
        let binding = s.home().join("quotra/session-valid.txt");
        fs::write(&binding, b"not-the-fingerprint").unwrap();
        assert_eq!(b.collect(&input("valid"), now()), Err(Error::Changed));
        assert_eq!(fs::read(&binding).unwrap(), b"not-the-fingerprint");
        fs::create_dir(sample(&s)).unwrap();
        assert_eq!(b.collect(&input("other"), now()), Err(Error::UnsafePath));
    }
    #[test]
    fn reparse_points_or_symlinks_are_refused_when_supported() {
        let s = Scratch::new();
        s.make_home();
        let target = s.0.join("unrelated.json");
        fs::write(&target, br#"{"keep":true}"#).unwrap();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&target, s.settings()).is_ok();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&target, s.settings()).is_ok();
        #[cfg(not(any(unix, windows)))]
        let linked = false;
        if linked {
            assert!(s.bridge().install().is_err());
            assert_eq!(fs::read(&target).unwrap(), br#"{"keep":true}"#);
        } else {
            eprintln!("symlink creation unavailable on this test host");
        }
    }
    #[cfg(windows)]
    fn dacl_sddl(path: &Path) -> String {
        use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr};
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn GetFileSecurityW(
                path: *const u16,
                info: u32,
                sd: *mut c_void,
                length: u32,
                needed: *mut u32,
            ) -> i32;
            fn ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd: *const c_void,
                rev: u32,
                info: u32,
                text: *mut *mut u16,
                len: *mut u32,
            ) -> i32;
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LocalFree(mem: *mut c_void) -> *mut c_void;
        }
        let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut size = 0;
        unsafe {
            GetFileSecurityW(path.as_ptr(), 4, ptr::null_mut(), 0, &mut size);
        }
        assert!(size > 0);
        let mut sd = vec![0u32; (size as usize).div_ceil(4)];
        assert_ne!(
            unsafe { GetFileSecurityW(path.as_ptr(), 4, sd.as_mut_ptr().cast(), size, &mut size) },
            0
        );
        let mut text = ptr::null_mut();
        let mut len = 0;
        assert_ne!(
            unsafe {
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    sd.as_ptr().cast(),
                    1,
                    4,
                    &mut text,
                    &mut len,
                )
            },
            0
        );
        let result =
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len as usize) })
                .trim_end_matches('\0')
                .to_owned();
        unsafe {
            LocalFree(text.cast());
        }
        result
    }
    #[test]
    #[cfg(windows)]
    fn settings_temp_and_replacement_preserve_dacl() {
        let s = Scratch::new();
        s.make_home();
        fs::write(s.settings(), br#"{"theme":"dark"}"#).unwrap();
        // Restrict the isolated synthetic settings file and disable inheritance.
        let user = std::env::var("USERNAME").unwrap();
        let principal = format!("{}:(F)", user);
        let output = std::process::Command::new("icacls")
            .arg(s.settings())
            .args(["/inheritance:r", "/grant:r", &principal])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "failed to protect isolated test settings"
        );
        let before = dacl_sddl(&s.settings());
        let temp = Temp::write_settings(&s.home(), &s.settings(), true, b"synthetic only").unwrap();
        // SetFileSecurityW can clear the auto-inherited bookkeeping bit while
        // retaining the protected DACL and ACEs; compare effective DACL text.
        assert_eq!(
            dacl_sddl(&temp.path).replace("D:PAI", "D:P"),
            before.replace("D:PAI", "D:P")
        );
        drop(temp);
        assert_eq!(s.bridge().install(), Ok(Change::Updated));
        assert_eq!(dacl_sddl(&s.settings()), before);
        assert_eq!(s.bridge().remove(), Ok(Change::Updated));
        assert_eq!(dacl_sddl(&s.settings()), before);
    }
    #[test]
    #[cfg(windows)]
    fn rejects_directory_junction() {
        let s = Scratch::new();
        let target = s.0.join("target");
        fs::create_dir(&target).unwrap();
        let link = s.0.join("junction");
        let output = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link.to_string_lossy().replace('/', "\\"))
            .arg(target.to_string_lossy().replace('/', "\\"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "could not create isolated junction"
        );
        let b = Bridge::new(link, "test command").unwrap();
        assert_eq!(b.install(), Err(Error::UnsafePath));
        assert!(!target.join("settings.json").exists());
    }
    #[test]
    #[cfg(not(windows))]
    fn refuses_existing_settings_when_acl_preservation_unavailable() {
        let s = Scratch::new();
        s.make_home();
        fs::write(s.settings(), br#"{"theme":"dark"}"#).unwrap();
        assert_eq!(s.bridge().install(), Err(Error::Unsupported));
        assert_eq!(fs::read(s.settings()).unwrap(), br#"{"theme":"dark"}"#);
    }
    #[test]
    fn reject_non_absolute_or_escaping_home() {
        assert!(matches!(
            Bridge::new("relative", "cmd"),
            Err(Error::UnsafePath)
        ));
        let s = Scratch::new();
        assert!(matches!(
            Bridge::new(s.0.join("x/../y"), "cmd"),
            Err(Error::UnsafePath)
        ));
        assert!(matches!(
            Bridge::new(s.0.join("home"), ""),
            Err(Error::UnsafePath)
        ));
    }
}

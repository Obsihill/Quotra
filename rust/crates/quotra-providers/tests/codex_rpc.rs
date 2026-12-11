#[cfg(feature = "fixture")]
#[test]
fn codex_synthetic_app_server_full_protocol() {
    use quotra_providers::codex::{self, FetchStatus};
    use chrono::{TimeZone, Utc};
    let exe=std::path::Path::new(env!("CARGO_BIN_EXE_synthetic-codex-server"));
    let home=std::env::temp_dir().join("quotra-fixture");
    let result=codex::fetch_app_server(exe,&home,Utc.with_ymd_and_hms(2026,10,12,0,0,0).unwrap());
    assert_eq!(result.status,FetchStatus::Ok,"{}",result.detail);
    let usage=result.usage.unwrap();
    assert_eq!(usage.weekly_used,Some(0.2));
    assert_eq!(usage.session_used,Some(0.01));
    assert_eq!(usage.plan,"plus");
    assert!(result.raw_json.is_none());
}

#[cfg(feature = "fixture")]
#[test]
fn codex_rpc_selected_bucket_uses_valid_alias_after_inf() {
    use chrono::{TimeZone, Utc};
    use quotra_providers::codex::{self, FetchStatus};
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_synthetic-codex-server"));
    let home = std::env::temp_dir().join("fake-inf-alias");
    let now = Utc.with_ymd_and_hms(2026, 10, 12, 0, 0, 0).unwrap();
    let result = codex::fetch_app_server(exe, &home, now);
    assert_eq!(result.status, FetchStatus::Ok, "{}", result.detail);
    let usage = result.usage.unwrap();
    assert_eq!(usage.weekly_used, Some(0.42));
    assert_eq!(usage.plan, "plus");
}

#[cfg(feature = "fixture")]
#[test]
fn codex_rpc_selected_bucket_preserves_duplicate_properties() {
    use chrono::{TimeZone, Utc};
    use quotra_providers::codex::{self, FetchStatus};
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_synthetic-codex-server"));
    let now = Utc.with_ymd_and_hms(2026, 10, 12, 0, 0, 0).unwrap();
    for mode in ["fake-duplicate-map", "fake-duplicate-legacy"] {
        let home = std::env::temp_dir().join(mode);
        let result = codex::fetch_app_server(exe, &home, now);
        assert_eq!(result.status, FetchStatus::Ok, "{mode}: {}", result.detail);
        let usage = result.usage.unwrap();
        // C# SelectBucket/TryGetProperty select last; the usage parser's
        // EnumerateObject visits every duplicate, while lookups take the last.
        assert_eq!(usage.weekly_used, Some(0.2), "{mode}");
        assert_eq!(usage.limit_reached, Some(true), "{mode}");
        assert_eq!(usage.windows_summary, "10080m:20%, 10080m:80%", "{mode}");
        assert_eq!(usage.plan, "plus", "{mode}");
        assert!(result.raw_json.is_none(), "{mode}");
    }
}

#[cfg(feature = "fixture")]
#[test]
fn codex_rpc_keeps_private_sentinel_names_as_objects() {
    use quotra_providers::codex::{self, FetchStatus};
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_synthetic-codex-server"));
    let home = std::env::temp_dir().join("fake-sentinel");
    let result = codex::fetch_app_server(exe, &home, chrono::Utc::now());
    assert_eq!(result.status, FetchStatus::Ok, "{}", result.detail);
    let usage = result.usage.unwrap();
    assert_eq!(usage.weekly_used, Some(0.2));
    assert_eq!(usage.windows_summary, "10080m:20%, 10080m:80%");
}

#[cfg(feature = "fixture")]
#[test]
fn codex_rpc_accepts_duplicate_heavy_frame_at_size_limit() {
    use quotra_providers::codex::{self, FetchStatus};
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_synthetic-codex-server"));
    let home = std::env::temp_dir().join("fake-duplicate-frame-limit");
    let result = codex::fetch_app_server(exe, &home, chrono::Utc::now());
    assert_eq!(result.status, FetchStatus::Ok, "{}", result.detail);
    let usage = result.usage.unwrap();
    assert_eq!(usage.weekly_used, Some(0.2));
    assert_eq!(usage.windows_summary, "10080m:20%, 10080m:80%");
}

#[cfg(feature = "fixture")]
#[test]
fn codex_rpc_validates_entire_json_before_extracting_bucket() {
    use quotra_providers::codex::{self, FetchStatus};
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_synthetic-codex-server"));
    for mode in ["fake-depth-safe", "fake-depth-outside", "fake-depth-inside", "fake-json-trailing", "fake-overwritten-invalid", "fake-number-outside"] {
        let home = std::env::temp_dir().join(mode);
        let result = codex::fetch_app_server(exe, &home, chrono::Utc::now());
        let overrange_valid = serde_json::from_str::<serde_json::Value>("1e400").is_ok();
        if mode == "fake-depth-safe" || (mode == "fake-number-outside" && overrange_valid) {
            assert_eq!(result.status, FetchStatus::Ok, "{mode}: {}", result.detail);
            assert_eq!(result.usage.unwrap().weekly_used, Some(0.2));
        } else {
            assert_eq!(result.status, FetchStatus::NoCredential, "{mode}");
            assert_eq!(result.detail, "Codex RPC invalid JSON", "{mode}");
            assert!(result.usage.is_none(), "{mode}");
        }
    }
}

#[cfg(feature = "fixture")]
#[test]
fn codex_synthetic_app_server_rejects_api_key_and_schema_changes() {
    use quotra_providers::codex::{self, FetchStatus};
    use chrono::Utc;
    let exe=std::path::Path::new(env!("CARGO_BIN_EXE_synthetic-codex-server"));
    let root=std::env::temp_dir().join("quotra-fixture");
    let api=codex::fetch_app_server(exe,&root.join("fake-api"),Utc::now());
    assert_eq!(api.status,FetchStatus::NoCredential);
    assert_eq!(api.detail,"Codex가 API 키로 로그인되어 있습니다.");
    let missing=codex::fetch_app_server(exe,&root.join("fake-no-account"),Utc::now());
    assert_eq!(missing.status,FetchStatus::NoCredential);
    assert_eq!(missing.detail,"Codex 클라이언트에 저장된 로그인이 없습니다.");
    let schema=codex::fetch_app_server(exe,&root.join("fake-schema"),Utc::now());
    assert_eq!(schema.status,FetchStatus::SchemaChanged);
}

#[cfg(feature = "fixture")]
#[test]
fn codex_rejects_malformed_accounts_before_publishing_quota() {
    use quotra_providers::codex::{self, FetchStatus};
    let exe=std::path::Path::new(env!("CARGO_BIN_EXE_synthetic-codex-server"));
    let root=std::env::temp_dir().join(format!("quotra-account-fixture-{}",std::process::id()));
    std::fs::create_dir(&root).unwrap();
    // The fixture would return a valid quota if the provider continued past account/read.
    for mode in ["fake-account-string", "fake-account-array", "fake-account-number", "fake-account-boolean", "fake-type-number", "fake-type-boolean", "fake-type-object", "fake-type-array"] {
        let home=root.join(mode);
        std::fs::create_dir(&home).unwrap();
        let result=codex::fetch_app_server(exe,&home,chrono::Utc::now());
        assert_eq!(result.status, FetchStatus::NoCredential, "{mode}: {}", result.detail);
        assert_eq!(result.detail, "Codex RPC invalid account", "{mode}");
        assert!(result.usage.is_none(), "{mode}");
        assert!(!home.join("quota-requested").exists(), "{mode}: quota was requested");
    }
    // C# accepts an absent, null or unrecognized string type; preserve that behavior.
    for mode in ["fake-account-empty-object", "fake-type-null", "fake-type-unknown"] {
        let home=root.join(mode);
        std::fs::create_dir(&home).unwrap();
        let result=codex::fetch_app_server(exe,&home,chrono::Utc::now());
        assert_eq!(result.status, FetchStatus::Ok, "{mode}: {}", result.detail);
        assert!(home.join("quota-requested").exists(), "{mode}: quota was not requested");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(feature = "fixture")]
#[test]
fn codex_rejects_oversize_unterminated_stdout() {
    use quotra_providers::codex::{self, FetchStatus};
    let exe=std::path::Path::new(env!("CARGO_BIN_EXE_synthetic-codex-server"));
    let home=std::env::temp_dir().join("fake-oversize");
    let result=codex::fetch_app_server(exe,&home,chrono::Utc::now());
    assert_eq!(result.status, FetchStatus::NoCredential);
    assert_eq!(result.detail, "Codex RPC reply too large");
}

#[cfg(feature = "fixture")]
#[test]
fn codex_completes_after_stdout_notifications_and_stderr_flood() {
    use quotra_providers::codex::{self, FetchStatus};
    let exe=std::path::Path::new(env!("CARGO_BIN_EXE_synthetic-codex-server"));
    let home=std::env::temp_dir().join("fake-flood");
    let result=codex::fetch_app_server(exe,&home,chrono::Utc::now());
    assert_eq!(result.status, FetchStatus::Ok, "{}", result.detail);
    assert_eq!(result.usage.unwrap().plan, "plus");
}
#[cfg(feature = "fixture")]
#[test]
fn forecast_binding_requires_the_same_account_before_and_after_quota() {
    use quotra_providers::codex;
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_synthetic-codex-server"));
    for (mode, expected) in [("fake-bound", true), ("fake-account-switch", false)] {
        let (result, binding) = codex::fetch_app_server_bound(
            exe, std::path::Path::new(mode), chrono::Utc::now(),
        );
        assert_eq!(result.ok(), expected);
        assert_eq!(binding.is_some(), expected);
    }
}

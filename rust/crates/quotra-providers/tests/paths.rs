use quotra_providers::codex;
use std::path::PathBuf;

#[test]
fn synthetic_codex_home_expansion_is_resolved_on_each_call() {
    let profile = if cfg!(windows) { "C:/quotra-synthetic-profile" } else { "/quotra-synthetic-profile" };
    let profile_variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    // This integration test is a separate process; no user credential is read.
    std::env::set_var(profile_variable, profile);
    std::env::set_var("CODEX_HOME", "~/first");
    assert_eq!(codex::auth_path().unwrap(),PathBuf::from(profile).join("first").join("auth.json"));
    std::env::set_var("QUOTRA_SYNTHETIC_DIR", "second");
    std::env::set_var("CODEX_HOME", "%QUOTRA_SYNTHETIC_DIR%");
    assert_eq!(codex::auth_path().unwrap(),PathBuf::from(profile).join("second").join("auth.json"));
    std::env::set_var("CODEX_HOME", "third");
    assert_eq!(codex::auth_path().unwrap(),PathBuf::from(profile).join("third").join("auth.json"));
}

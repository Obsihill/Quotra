//! Selection rules for the future Rust update channel. This module does not
//! download or execute code; a signed installer and trusted publisher policy
//! are required before an automatic installer can be enabled.
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Version(u64, u64, u64);

impl Version {
    fn parse(value: &str) -> Option<Self> {
        let mut parts = value.split('.');
        fn part(s: &str) -> Option<u64> {
            if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|c| c.is_ascii_digit()) { return None; }
            s.parse().ok()
        }
        let result = Self(part(parts.next()?)?, part(parts.next()?)?, part(parts.next()?)?);
        if parts.next().is_some() { return None; }
        Some(result)
    }
}

/// Returns the expected release tag only for a strictly newer stable Rust
/// installer, excluding draft, prerelease, C# and unrelated release assets.
#[allow(dead_code)]
pub(crate) fn available_release(current: &str, json: &str) -> Option<String> {
    if json.len() > 1024 * 1024 { return None; }
    let current = Version::parse(current)?;
    let release: Value = serde_json::from_str(json).ok()?;
    if release.get("draft")?.as_bool()? || release.get("prerelease")?.as_bool()? { return None; }
    let tag = release.get("tag_name")?.as_str()?;
    let version_str = tag.strip_prefix("rust-v")?;
    if Version::parse(version_str)? <= current { return None; }
    let expected_name = format!("Quotra-Rust-Setup-{version_str}-win-x64.exe");
    let expected_url = format!("https://github.com/Obsihill/Quotra/releases/download/{tag}/{expected_name}");
    let assets = release.get("assets")?.as_array()?;
    let mut matches = assets.iter().filter(|asset| {
        asset.get("name").and_then(Value::as_str) == Some(expected_name.as_str())
            && asset.get("browser_download_url").and_then(Value::as_str) == Some(expected_url.as_str())
            && asset.get("state").and_then(Value::as_str) == Some("uploaded")
    });
    matches.next()?;
    if matches.next().is_some() { return None; }
    Some(tag.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(tag: &str, name: &str, url: &str) -> String {
        json!({"draft":false,"prerelease":false,"tag_name":tag,"assets":[{"name":name,"browser_download_url":url,"state":"uploaded"}]}).to_string()
    }
    #[test]
    fn accepts_only_newer_rust_installer_at_expected_url() {
        let tag = "rust-v1.2.3";
        let name = "Quotra-Rust-Setup-1.2.3-win-x64.exe";
        let url = "https://github.com/Obsihill/Quotra/releases/download/rust-v1.2.3/Quotra-Rust-Setup-1.2.3-win-x64.exe";
        let good = release(tag, name, url);
        assert_eq!(available_release("1.2.2", &good).as_deref(), Some(tag));
        assert_eq!(available_release("1.2.3", &good), None);
        assert_eq!(available_release("2.0.0", &good), None);
        assert_eq!(available_release("1.0.0", &release(tag, name, "https://example.com/file.exe")), None);
        assert_eq!(available_release("1.0.0", &release("v1.2.3", name, url)), None);
        assert_eq!(available_release("1.0.0", &good.replace("\"draft\":false", "\"draft\":true")), None);
        assert_eq!(available_release("1.0.0", &good.replace("\"prerelease\":false", "\"prerelease\":true")), None);
    }
    #[test]
    fn rejects_invalid_versions_and_duplicate_assets() {
        for value in ["01.2.3", "1.2", "1.2.3-beta", "-1.2.3", "1.2.3.4", "18446744073709551616.0.0"] {
            assert!(Version::parse(value).is_none(), "{value}");
        }
        let asset = json!({"name":"Quotra-Rust-Setup-1.2.3-win-x64.exe","browser_download_url":"https://github.com/Obsihill/Quotra/releases/download/rust-v1.2.3/Quotra-Rust-Setup-1.2.3-win-x64.exe","state":"uploaded"});
        let duplicate = json!({"draft":false,"prerelease":false,"tag_name":"rust-v1.2.3","assets":[asset.clone(),asset]}).to_string();
        assert_eq!(available_release("1.0.0", &duplicate), None);
    }
}

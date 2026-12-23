//! Read only Claude Desktop's v2 usage samples. Never open the browser profile.
use chrono::{DateTime, Utc};
use quotra_providers::{ProviderSnapshot, WindowUsage};
use serde_json::Value;
use std::{
    env,
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const LIMIT: u64 = 2 * 1024 * 1024;
pub(crate) const MAX_AGE_MS: i64 = 30 * 60 * 1000;

pub(crate) fn path() -> Option<PathBuf> {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".config"))
        })?;
    Some(config.join("Claude/plan-usage-history.json"))
}

pub(crate) fn read(path: &Path) -> Option<(String, ProviderSnapshot)> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let m = f.metadata().ok()?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o022 != 0
        || m.len() > LIMIT
    {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != m.len() {
        return None;
    }
    parse(
        &serde_json::from_slice(&bytes).ok()?,
        Utc::now().timestamp_millis(),
    )
}

fn parse(data: &Value, now: i64) -> Option<(String, ProviderSnapshot)> {
    if data["version"].as_u64() != Some(2) {
        return None;
    }
    let mut latest = None;
    let mut org = None;
    for sample in data["samples"].as_array()? {
        let t = sample["t"].as_i64()?;
        if t > now {
            return None;
        }
        if now.checked_sub(t)? >= MAX_AGE_MS {
            continue;
        }
        let id = sample["org"].as_str()?;
        if id.len() != 36
            || !id.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
            || id == "00000000-0000-0000-0000-000000000000"
        {
            return None;
        }
        if org.replace(id).is_some_and(|prev| prev != id) {
            return None;
        }
        if latest.is_none_or(|(last, _)| t >= last) {
            latest = Some((t, &sample["u"]));
        }
    }
    let (t, u) = latest?;
    let window = |key: &str| {
        let used = u[key].as_f64().filter(|x| (0.0..=100.0).contains(x))?;
        Some(WindowUsage {
            used: used / 100.,
            resets_at: None,
        })
    };
    let session = window("fh")?;
    let week = window("sd");
    if week.is_none() && !u["sd"].is_null() {
        return None;
    }
    let (primary, secondary, label) = match week {
        Some(w) => (w, Some(session), "주간"),
        None => (session, None, "5시간"),
    };
    Some((
        org?.to_owned(),
        ProviderSnapshot {
            primary: Some(primary),
            secondary,
            primary_label: Some(label.into()),
            secondary_label: Some("5시간".into()),
            captured_at: Some(DateTime::from_timestamp_millis(t)?),
            ..Default::default()
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn desktop_windows_and_timestamp() {
        let mut data = json!({"version":2,"samples":[{"t":200,"org":"12345678-1234-1234-1234-123456789abc","u":{"fh":0,"sd":72}}]});
        let (_, s) = parse(&data, 300).unwrap();
        assert_eq!(s.primary.unwrap().used, 0.72);
        assert_eq!(s.secondary.unwrap().used, 0.);
        assert_eq!(s.captured_at.unwrap().timestamp_millis(), 200);
        assert!(parse(&data, 200 + MAX_AGE_MS).is_none());
        assert!(parse(&data, 199).is_none());
        data["samples"][0]["u"] = json!({"fh":100});
        assert_eq!(parse(&data, 300).unwrap().1.primary.unwrap().used, 1.);
        data["samples"][0]["u"] = json!({"fh":101});
        assert!(parse(&data, 300).is_none());
    }
    #[test]
    fn reject_ambiguous_or_unknown() {
        let mut data = json!({"version":2,"samples":[
            {"t":100,"org":"12345678-1234-1234-1234-123456789abc","u":{"fh":7}},
            {"t":200,"org":"12345678-1234-1234-1234-123456789def","u":{"fh":52}}]});
        assert!(parse(&data, 300).is_none());
        assert!(parse(&data, 100 + MAX_AGE_MS).is_some());
        data["version"] = json!(3);
        assert!(parse(&data, 100 + MAX_AGE_MS).is_none());
    }
}

//! Passive discovery within Claude Desktop's own Windows HTTP cache.
//! Only read an entry's streams after the cache key matches the usage endpoint.
//! No cookies, session storage, account files, network calls, or cache writes.
use chrono::{DateTime, Duration, Utc};
use quotra_providers::{ProviderSnapshot, WindowUsage};
use quotra_runtime::{CancellationToken, FetchError};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf, Prefix},
    time::SystemTime,
};

mod blockfile;
mod response;
mod simple;

pub(crate) const NOTE: &str = "Claude Desktop usage";
pub(crate) const MISSING: &str = "Claude Desktop usage missing";
pub(crate) const AMBIGUOUS: &str = "Claude Desktop usage ambiguous";
pub(crate) const MAX_AGE: Duration = Duration::minutes(30);
const MAX_META: usize = 64 * 1024;
const MAX_BODY: usize = 64 * 1024;
const REPARSE_POINT: u32 = 0x400;

struct Record {
    org: String,
    meta: Vec<u8>,
    body: Vec<u8>,
    modified: Option<SystemTime>,
}

fn regular(path: &Path) -> Option<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && meta.file_attributes() & REPARSE_POINT == 0).then_some(file)
}

fn read_at(file: &mut File, offset: u64, len: usize) -> Option<Vec<u8>> {
    // Each caller imposes the format-specific limit. The largest single read
    // is the blockfile index. read_exact rejects incomplete or shrinking files.
    if len > 4 * 1024 * 1024 {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = vec![0; len];
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn usage_org(key: &[u8]) -> Option<String> {
    // Chromium HttpCache::GenerateCacheKeyInternal, GETs with no upload.
    let key = std::str::from_utf8(key).ok()?;
    let key = key
        .strip_prefix("1/0/")
        .or_else(|| key.strip_prefix("0/0/"))
        .unwrap_or(key);
    let url = key
        .strip_prefix("_dk_https://claude.ai https://claude.ai ")
        .unwrap_or(key);
    let path = url.split_once('?').map_or(url, |(path, _)| path);
    let org = path
        .strip_prefix("https://claude.ai/api/organizations/")?
        .strip_suffix("/usage")?;
    let id = uuid::Uuid::try_parse(org).ok()?;
    (org.len() == 36 && !id.is_nil()).then(|| id.to_string())
}

fn safe_dir(path: &Path) -> bool {
    if !path.is_absolute()
        || !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        || path.components().any(|part| match part {
            Component::ParentDir => true,
            Component::Normal(s) => s.to_string_lossy().contains(':'),
            _ => false,
        })
    {
        return false;
    }
    // Check parents from the drive down, before enumerating any directory.
    let mut dir = PathBuf::new();
    for part in path.components() {
        dir.push(part);
        if !matches!(part, Component::Normal(_)) {
            continue;
        }
        if !fs::symlink_metadata(&dir)
            .is_ok_and(|meta| meta.is_dir() && meta.file_attributes() & REPARSE_POINT == 0)
        {
            return false;
        }
    }
    true
}

fn profiles() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(roaming) = std::env::var_os("APPDATA").map(PathBuf::from) {
        roots.push(roaming.join("Claude"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        roots.push(local.join("Claude"));
        roots.push(local.join("Claude-Data"));
        for family in ["Claude_pzs8sxrjxfjjc", "AnthropicPBC.Claude_fnn82j28hfe8t"] {
            roots.push(
                local
                    .join("Packages")
                    .join(family)
                    .join(r"LocalCache\Roaming\Claude"),
            );
            roots.push(local.join("Claude-Data").join(family.to_ascii_lowercase()));
        }
    }
    roots.sort();
    roots.dedup();
    roots.retain(|root| safe_dir(root));
    let mut profiles = roots.clone();
    for root in roots {
        let partitions = root.join("Partitions");
        if !safe_dir(&partitions) {
            continue;
        }
        if let Ok(dirs) = fs::read_dir(partitions) {
            for entry in dirs.flatten().take(16) {
                if safe_dir(&entry.path()) {
                    profiles.push(entry.path());
                }
            }
        }
    }
    profiles
}

pub(crate) fn fetch(cancel: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
    let now = Utc::now();
    let mut latest: Option<(PathBuf, String, ProviderSnapshot)> = None;
    for profile in profiles() {
        let dir = profile.join("Cache").join("Cache_Data");
        if !safe_dir(&dir) {
            continue;
        }
        if cancel.is_cancelled() {
            return Err(FetchError::Failed("Cancelled".into()));
        }
        let mut records = if regular(&dir.join("data_0")).is_some() {
            blockfile::records(&dir, || cancel.is_cancelled())
        } else {
            Vec::new()
        };
        records.extend(simple::records(&dir, now, cancel));
        for record in records {
            if cancel.is_cancelled() {
                return Err(FetchError::Failed("Cancelled".into()));
            }
            let Some(snapshot) = response::snapshot(&record, now) else {
                continue;
            };
            if let Some((prev, org, old)) = &latest {
                // No account selector is exposed by the cached usage response.
                if prev != &profile || org != &record.org {
                    return Err(FetchError::NotConnected(AMBIGUOUS.into()));
                }
                if old.captured_at >= snapshot.captured_at {
                    continue;
                }
            }
            latest = Some((profile.clone(), record.org, snapshot));
        }
    }
    latest
        .map(|(_, _, snapshot)| snapshot)
        .ok_or_else(|| FetchError::NotConnected(MISSING.into()))
}

#[cfg(test)]
pub(crate) mod tests;

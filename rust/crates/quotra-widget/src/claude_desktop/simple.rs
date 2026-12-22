//! Chromium net/disk_cache/simple/simple_entry_format.h (normal stream files).
use super::*;
use sha2::{Digest, Sha256};

const HEADER: usize = 24;
const FOOTER: usize = 24;
const MAX_KEY: usize = 2048;
const MAGIC: u64 = 0xfcfb6d1ba7725c30;
const EOF: u64 = 0xf4fa6f45970d41d8;

pub(super) fn records(dir: &Path, now: DateTime<Utc>, cancel: &CancellationToken) -> Vec<Record> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten().take(32_768) {
        if cancel.is_cancelled() {
            break;
        }
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|s| s.strip_suffix("_0")) else {
            continue;
        };
        if stem.len() != 16 || !stem.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file()
            || meta.file_attributes() & REPARSE_POINT != 0
            || meta.len() > (MAX_KEY + MAX_BODY + MAX_META + HEADER + 2 * FOOTER + 32) as u64
        {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if now - DateTime::<Utc>::from(modified) <= MAX_AGE {
            candidates.push((modified, entry.path()));
        }
    }
    candidates.sort_unstable_by_key(|(at, _)| std::cmp::Reverse(*at));
    candidates
        .into_iter()
        .take(1024)
        .take_while(|_| !cancel.is_cancelled())
        .filter_map(|(_, path)| read_entry(&path))
        .take(32)
        .collect()
}

fn footer(bytes: &[u8], stream: &[u8]) -> Option<()> {
    let flags = u32::from_le_bytes(bytes.get(8..12)?.try_into().ok()?);
    if !bytes.starts_with(&EOF.to_le_bytes()) || flags & !3 != 0 {
        return None;
    }
    if flags & 1 != 0 && bytes.get(12..16)? != crc32fast::hash(stream).to_le_bytes() {
        return None;
    }
    Some(())
}

fn read_entry(path: &Path) -> Option<Record> {
    let mut file = regular(path)?;
    let info = file.metadata().ok()?;
    let size = usize::try_from(info.len()).ok()?;
    let header = read_at(&mut file, 0, HEADER)?;
    if !header.starts_with(&MAGIC.to_le_bytes()) {
        return None;
    }
    let key_size = u32::from_le_bytes(header[12..16].try_into().ok()?) as usize;
    if key_size > MAX_KEY {
        return None;
    }
    let key = read_at(&mut file, HEADER as u64, key_size)?;
    let org = usage_org(&key)?;
    let offset = HEADER + key_size;
    let len = size.checked_sub(offset)?;
    if !(2 * FOOTER..=MAX_BODY + MAX_META + 2 * FOOTER + 32).contains(&len) {
        return None;
    }
    let bytes = read_at(&mut file, offset as u64, len)?;
    let (prefix, eof0) = bytes.split_at(len - FOOTER);
    let meta_len = u32::from_le_bytes(eof0[16..20].try_into().ok()?) as usize;
    if meta_len > MAX_META {
        return None;
    }
    let trailer = if eof0[8] & 2 != 0 { 32 } else { 0 };
    let end = prefix.len().checked_sub(trailer)?;
    if trailer != 0 && prefix[end..] != Sha256::digest(&key)[..] {
        return None;
    }
    let (stream1, meta) = prefix[..end].split_at(end.checked_sub(meta_len)?);
    let (body, eof1) = stream1.split_at(stream1.len().checked_sub(FOOTER)?);
    if body.is_empty() || body.len() > MAX_BODY {
        return None;
    }
    footer(eof0, meta)?;
    footer(eof1, body)?;
    let modified = info.modified().ok()?;
    if file.metadata().ok()?.modified().ok()? != modified {
        return None;
    }
    Some(Record {
        org,
        meta: meta.to_vec(),
        body: body.to_vec(),
        modified: Some(modified),
    })
}

use super::*;
use flate2::{write::GzEncoder, Compression};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Write;

pub(crate) const ORG: &str = "00000000-0000-4000-8000-000000000001";
fn key(org: &str) -> String {
    format!("1/0/_dk_https://claude.ai https://claude.ai https://claude.ai/api/organizations/{org}/usage")
}

pub(super) fn meta(at: DateTime<Utc>, encoding: &str) -> Vec<u8> {
    let micros = at.timestamp_micros() + 11_644_473_600_000_000;
    let mut bytes = vec![0; 4];
    bytes.extend(0x8000_0003_u32.to_le_bytes());
    bytes.extend(4_u32.to_le_bytes());
    for _ in 0..3 {
        bytes.extend(micros.to_le_bytes());
    }
    let header = format!(
        "HTTP/1.1 200 OK\0Content-Type: application/json\0Content-Encoding: {encoding}\0\0"
    );
    bytes.extend((header.len() as u32).to_le_bytes());
    bytes.extend(header.as_bytes());
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    let len = (bytes.len() - 4) as u32;
    bytes[..4].copy_from_slice(&len.to_le_bytes());
    bytes
}

fn body(at: DateTime<Utc>, used: u32) -> Vec<u8> {
    json!({
        "five_hour": {"utilization": used, "resets_at": (at + Duration::hours(2)).to_rfc3339()},
        "seven_day": {"utilization": 40, "resets_at": (at + Duration::days(3)).to_rfc3339()}
    })
    .to_string()
    .into_bytes()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

pub(crate) fn fixture(org: &str, at: DateTime<Utc>, used: u32) -> Vec<u8> {
    let key = key(org);
    let mut bytes = Vec::new();
    bytes.extend(0xfcfb6d1ba7725c30_u64.to_le_bytes());
    bytes.extend(5u32.to_le_bytes());
    bytes.extend((key.len() as u32).to_le_bytes());
    bytes.extend([0; 8]);
    bytes.extend(key.as_bytes());
    let compressed = gzip(&body(at, used));
    let meta = meta(at, "gzip");
    for (stream, size) in [(&compressed, 0), (&meta, meta.len() as u32)] {
        bytes.extend(stream);
        if size > 0 {
            bytes.extend(Sha256::digest(key.as_bytes()));
        }
        bytes.extend(0xf4fa6f45970d41d8_u64.to_le_bytes());
        bytes.extend(if size > 0 { 3u32 } else { 1u32 }.to_le_bytes());
        bytes.extend(crc32fast::hash(stream).to_le_bytes());
        bytes.extend(size.to_le_bytes());
        bytes.extend([0; 4]);
    }
    bytes
}

#[test]
fn allows_only_claude_usage_keys() {
    let original = key(ORG);
    assert_eq!(usage_org(original.as_bytes()).as_deref(), Some(ORG));
    let url = original.rsplit_once(' ').unwrap().1;
    assert!(usage_org(format!("1/0/{url}?client=desktop").as_bytes()).is_some());
    for bad in [
        format!("https://invalid.test/?url={url}"),
        url.replace("claude.ai", "claude.ai.invalid"),
        url.replace("https:", "http:"),
        url.replace(ORG, "../bad"),
        format!("{url}/other"),
        format!("prefix {original}"),
        url.replace("usage", "messages"),
    ] {
        assert!(usage_org(bad.as_bytes()).is_none());
    }
}

#[test]
fn rejects_stale_future_truncated_error_and_oversized_results() {
    let now = Utc::now();
    let mut r = Record {
        org: ORG.into(),
        meta: meta(now, ""),
        body: body(now, 42),
        modified: Some(SystemTime::now()),
    };
    for at in [
        now - MAX_AGE - Duration::seconds(1),
        now + Duration::seconds(1),
    ] {
        r.meta = meta(at, "");
        assert!(response::snapshot(&r, now).is_none());
    }
    r.meta = meta(now, "");
    r.meta[5] |= 16;
    assert!(response::snapshot(&r, now).is_none());
    r.meta = meta(now, "");
    let code = r.meta.windows(3).position(|s| s == b"200").unwrap();
    r.meta[code] = b'4';
    assert!(response::snapshot(&r, now).is_none());
    r.meta = meta(now, "gzip");
    let mut big = body(now, 42);
    big.resize(MAX_BODY + 1, b' ');
    r.body = gzip(&big);
    assert!(response::snapshot(&r, now).is_none());
    r.body = gzip(&body(now, 42));
    r.meta.truncate(20);
    assert!(response::snapshot(&r, now).is_none());
}

#[test]
fn accepts_zstd_and_filters_expired_or_invalid_windows() {
    let now = Utc::now();
    let data = body(now, 42);
    // A single Zstandard frame containing one last raw block.
    let mut z = vec![
        0x28,
        0xb5,
        0x2f,
        0xfd,
        0x20,
        u8::try_from(data.len()).unwrap(),
    ];
    z.extend(&((data.len() as u32) << 3 | 1).to_le_bytes()[..3]);
    z.extend(&data);
    let mut r = Record {
        org: ORG.into(),
        meta: meta(now, "zstd"),
        body: z,
        modified: None,
    };
    let snapshot = response::snapshot(&r, now).unwrap();
    assert_eq!(snapshot.secondary.unwrap().used, 0.42);
    assert_eq!(snapshot.primary.unwrap().used, 0.40);
    assert_eq!(snapshot.history_key, None);
    r.meta = meta(now, "");
    r.body = body(now - Duration::hours(3), 10);
    assert!(response::snapshot(&r, now).unwrap().secondary.is_none());
    r.body = body(now - Duration::days(4), 10);
    assert!(response::snapshot(&r, now).is_none());
    r.body = body(now, 101);
    assert!(response::snapshot(&r, now).unwrap().secondary.is_none());
    r.body = br#"{"five_hour":{"utilization":0,"resets_at":null}}"#.to_vec();
    let only = response::snapshot(&r, now).unwrap();
    assert_eq!(only.primary_label.as_deref(), Some("5시간"));
    assert!(only.primary.unwrap().resets_at.is_none());
}

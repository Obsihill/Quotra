//! The HTTP cache stores a Chromium HttpResponseInfo pickle in stream 0 and
//! the response body in stream 1. Never use a file touch as a fresh sample.
use super::*;
use flate2::read::{GzDecoder, ZlibDecoder};

const EPOCH_US: i64 = 11_644_473_600_000_000;

fn word(bytes: &[u8], pos: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(pos..pos + 4)?.try_into().ok()?,
    ))
}

fn timestamp(bytes: &[u8], pos: usize) -> Option<DateTime<Utc>> {
    let micros = i64::from_le_bytes(bytes.get(pos..pos + 8)?.try_into().ok()?);
    DateTime::from_timestamp_micros(micros.checked_sub(EPOCH_US)?)
}

fn response_info(meta: &[u8]) -> Option<(DateTime<Utc>, String, bool)> {
    if word(meta, 0)? as usize != meta.len().checked_sub(4)? {
        return None;
    }
    let flags = word(meta, 4)?;
    if flags & 255 != 3 || flags & (1 << 12) != 0 {
        return None;
    } // truncated
    let (extra, pos) = if flags & (1 << 31) != 0 {
        (word(meta, 8)?, 20)
    } else {
        (0, 16)
    };
    let mut captured = timestamp(meta, pos)?;
    let mut start = pos + 8;
    if extra & 4 != 0 {
        if let Some(original) = timestamp(meta, start).filter(|at| at.timestamp() > 0) {
            captured = captured.min(original);
        }
        start += 8;
    }
    let len = word(meta, start)? as usize;
    start += 4;
    let mut headers = meta.get(start..start.checked_add(len)?)?.split(|b| *b == 0);
    let mut status = std::str::from_utf8(headers.next()?)
        .ok()?
        .split_ascii_whitespace();
    if !status.next()?.starts_with("HTTP/") || status.next()? != "200" {
        return None;
    }
    let mut encoding = String::new();
    for header in headers {
        if header.is_empty() {
            break;
        }
        let Some((name, value)) = std::str::from_utf8(header).ok()?.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("content-encoding") {
            encoding = value.trim().to_ascii_lowercase();
        }
    }
    Some((captured, encoding, extra & (1 << 4) != 0))
}

fn limited(reader: impl Read) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    reader
        .take(MAX_BODY as u64 + 1)
        .read_to_end(&mut out)
        .ok()?;
    (out.len() <= MAX_BODY).then_some(out)
}

fn zstd(body: &[u8]) -> Option<Vec<u8>> {
    // Bound both the window allocated before the first read and the decoded output.
    if !body.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return None;
    }
    let descriptor = *body.get(4)?;
    if descriptor & 3 != 0 {
        return None;
    } // no dictionaries
    if descriptor & 0x20 != 0 {
        // Single segment, window == content size. Usage is at most 64 KiB.
        let size = match descriptor >> 6 {
            0 => *body.get(5)? as u64,
            1 => u16::from_le_bytes(body.get(5..7)?.try_into().ok()?) as u64 + 256,
            2 => word(body, 5)? as u64,
            _ => u64::from_le_bytes(body.get(5..13)?.try_into().ok()?),
        };
        if size > MAX_BODY as u64 {
            return None;
        }
    } else if *body.get(5)? > 13 << 3 {
        return None; // 8 MiB
    }
    limited(ruzstd::decoding::StreamingDecoder::new(body).ok()?)
}

fn decode(body: &[u8], encoding: &str, disk_zstd: bool) -> Option<Vec<u8>> {
    let unpacked;
    let body = if disk_zstd {
        unpacked = zstd(body)?;
        unpacked.as_slice()
    } else {
        body
    };
    if body.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{') {
        return Some(body.to_vec());
    }
    match encoding {
        "br" => limited(brotli_decompressor::Decompressor::new(body, 4096)),
        "gzip" | "x-gzip" => limited(GzDecoder::new(body)),
        "deflate" => limited(ZlibDecoder::new(body)),
        "zstd" | "" => zstd(body),
        _ => None,
    }
}

pub(super) fn snapshot(record: &Record, now: DateTime<Utc>) -> Option<ProviderSnapshot> {
    let (captured, encoding, disk_zstd) = response_info(&record.meta)?;
    if captured > now || now - captured > MAX_AGE {
        return None;
    }
    if let Some(modified) = record.modified {
        if now - DateTime::<Utc>::from(modified) > MAX_AGE {
            return None;
        }
    }
    let data = decode(&record.body, &encoding, disk_zstd)?;
    let root: serde_json::Value = serde_json::from_slice(&data).ok()?;
    let usage = quotra_claude::usage::parse_usage_value(&root, None).ok()?;
    let window = |name: &str, value: quotra_claude::usage::Window| {
        if root[name]["utilization"].as_f64()? > 100.0 {
            return None;
        }
        match value.resets_at {
            Some(at) if at > now => {}
            None if value.used == 0.0 && root[name].get("resets_at")?.is_null() => {}
            _ => return None,
        }
        Some(WindowUsage {
            used: value.used,
            resets_at: value.resets_at,
        })
    };
    let (weekly, session) = if usage.primary_label == "주간" {
        (
            window("seven_day", usage.primary),
            usage.secondary.and_then(|s| window("five_hour", s)),
        )
    } else {
        (None, window("five_hour", usage.primary))
    };
    let (primary, secondary, label) = match weekly {
        Some(w) => (w, session, "주간"),
        None => (session?, None, "5시간"),
    };
    Some(ProviderSnapshot {
        primary: Some(primary),
        secondary,
        plan: None,
        note: Some(NOTE.into()),
        // The org in the URL cannot distinguish two users in the same team.
        history_key: None,
        captured_at: Some(captured),
        primary_label: Some(label.into()),
        secondary_label: Some("5시간".into()),
    })
}

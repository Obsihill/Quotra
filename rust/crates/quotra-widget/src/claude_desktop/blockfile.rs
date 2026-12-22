//! Read-only subset of Chromium net/disk_cache/blockfile/{disk_format*.h,addr.h}.
//! Only the active index supplies entry addresses. Never search a data file for keys.

use super::{read_at, regular, usage_org, Record, MAX_BODY, MAX_META};
use std::{collections::HashMap, fs::File, path::Path};

const INDEX_HEADER: usize = 368;
const BLOCK_HEADER: usize = 8192;
const KEY: usize = 96;
const MAX_VISITS: usize = 65_536;
const MAX_CHAIN: usize = 32;
const MAX_MATCHES: usize = 16;

fn read(file: &mut File, offset: usize, len: usize) -> Option<Vec<u8>> {
    read_at(file, offset as u64, len).filter(|bytes| bytes.len() == len)
}

// All field offsets below are fixed within an exact-length read.
fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

// Chromium base::PersistentHash (SuperFastHash), for keys and structure checksums.
fn hash(bytes: &[u8]) -> u32 {
    let mut h = bytes.len() as u32;
    let (chunks, remainder) = bytes.as_chunks::<4>();
    for chunk in chunks {
        let pair = word(chunk, 0);
        h = h.wrapping_add(pair & 0xffff);
        h ^= (h << 16) ^ ((pair >> 16) << 11);
        h = h.wrapping_add(h >> 11);
    }
    match remainder {
        [a] => {
            h = h.wrapping_add(*a as i8 as u32);
            h ^= h << 10;
            h = h.wrapping_add(h >> 1);
        }
        [a, b, rest @ ..] => {
            h = h.wrapping_add(u16::from_le_bytes([*a, *b]) as u32);
            if let [c] = rest {
                h ^= (h << 16) ^ ((*c as i8 as u32) << 18);
                h = h.wrapping_add(h >> 11);
            } else {
                h ^= h << 11;
                h = h.wrapping_add(h >> 17);
            }
        }
        [] => {}
    }
    for (left, right) in [(3, 5), (4, 17), (25, 6)] {
        h ^= h << left;
        h = h.wrapping_add(h >> right);
    }
    h
}

fn checksum_ok(bytes: &[u8], at: usize) -> bool {
    let stored = word(bytes, at);
    stored == 0 || stored == hash(&bytes[..at])
}

fn count(addr: u32) -> usize {
    ((addr >> 24) & 3) as usize + 1
}

fn overlaps(a: u32, b: u32) -> bool {
    if a >> 28 == 8 || b >> 28 == 8 {
        return a == b;
    }
    let start = |addr: u32| (addr & 0x00ff_ffff) as usize; // selector and block
    start(a) < start(b) + count(b) && start(b) < start(a) + count(a)
}

struct Blocks<'a> {
    dir: &'a Path,
    // At most 256 selectors. Cache headers and failed opens, never file contents.
    files: HashMap<u8, Option<(File, Vec<u8>)>>,
}

fn open_blocks(dir: &Path, id: u8) -> Option<(File, Vec<u8>)> {
    let mut file = regular(&dir.join(format!("data_{id}")))?;
    let h = read(&mut file, 0, BLOCK_HEADER)?;
    let size = word(&h, 12) as usize;
    let max = word(&h, 20) as usize;
    // BlockFileHeader.updating (56) is nonzero during allocation changes.
    if word(&h, 0) != 0xc104_cac3
        || word(&h, 4) != 0x20000
        || word(&h, 8) as u16 != u16::from(id)
        || !matches!(size, 36 | 256 | 1024 | 4096)
        || max > (BLOCK_HEADER - 80) * 8
        || !(1..=max).contains(&(word(&h, 16) as usize))
        || word(&h, 56) != 0
        || file.metadata().ok()?.len() < (BLOCK_HEADER + max * size) as u64
    {
        return None;
    }
    Some((file, h))
}

impl<'a> Blocks<'a> {
    fn new(dir: &'a Path) -> Self {
        Self {
            dir,
            files: HashMap::new(),
        }
    }

    fn block(&mut self, addr: u32, size: usize, offset: usize, len: usize) -> Option<Vec<u8>> {
        let kind = addr >> 28;
        let id = (addr >> 16) as u8;
        let first = (addr & 0xffff) as usize;
        let n = count(addr);
        if !matches!((kind, size), (9, 36) | (10, 256) | (11, 1024) | (12, 4096))
            || addr & 0x0c00_0000 != 0
            || (id < 4 && kind != 9 + u32::from(id))
            || (size == 36 && n != 1)
            || first % 4 + n > 4
            || offset + len > size * n
        {
            return None;
        }
        let (file, h) = self
            .files
            .entry(id)
            .or_insert_with(|| open_blocks(self.dir, id))
            .as_mut()?;
        let mask = ((1u8 << n) - 1) << (first % 8);
        if word(h, 12) as usize != size
            || first + n > word(h, 20) as usize
            || h[80 + first / 8] & mask != mask
        {
            return None;
        }
        read(file, BLOCK_HEADER + first * size + offset, len)
    }

    fn stream(&mut self, addr: u32, len: usize) -> Option<Vec<u8>> {
        // Addr::RequiredFileType switches at 1 KiB, 4 KiB and *above* 16 KiB.
        let size = match len {
            0 => return None,
            1..=1023 => 256,
            1024..=4095 => 1024,
            4096..=16384 => 4096,
            _ if addr >> 28 == 8 && addr != 0x8000_0000 => {
                let name = format!("f_{:06x}", addr & 0x0fff_ffff);
                let mut file = regular(&self.dir.join(name))?;
                if file.metadata().ok()?.len() != len as u64 {
                    return None;
                }
                return read(&mut file, 0, len);
            }
            _ => return None,
        };
        if count(addr) != len.div_ceil(size) {
            return None;
        }
        self.block(addr, size, 0, len)
    }
}

struct Link {
    addr: u32,
    bytes: Vec<u8>, // EntryStore prefix, plus the inline key only for a match
    org: Option<String>,
}

impl Link {
    // Never follow a collision pointer into a known stream, or share another
    // entry's stream. Only the addresses in the already-read header are needed.
    fn owns(&self, addr: u32) -> bool {
        overlaps(self.addr, addr)
            || (56..72)
                .step_by(4)
                .any(|at| overlaps(word(&self.bytes, at), addr))
    }
}

fn chain(
    files: &mut Blocks<'_>,
    mut addr: u32,
    slot: usize,
    mask: usize,
    left: &mut usize,
) -> Option<Vec<Link>> {
    let mut links = Vec::<Link>::new();
    while addr != 0 {
        if *left == 0 || links.len() == MAX_CHAIN || links.iter().any(|l| l.owns(addr)) {
            return None;
        }
        *left -= 1;
        let mut bytes = files.block(addr, 256, 0, KEY)?;
        let state = word(&bytes, 20);
        if word(&bytes, 0) as usize & mask != slot || !checksum_ok(&bytes, 92) || state > 2 {
            return None;
        }
        let mut org = None;
        if state == 0 && word(&bytes, 36) == 0 && word(&bytes, 72) == 0 {
            let len = word(&bytes, 32) as usize;
            if len == 0 || len >= 4 * 256 - KEY || (KEY + len) / 256 + 1 != count(addr) {
                return None;
            }
            let key = files.block(addr, 256, KEY, len + 1)?;
            if key[len] != 0 || key[..len].contains(&0) || hash(&key[..len]) != word(&bytes, 0) {
                return None;
            }
            org = usage_org(&key[..len]);
            if org.is_some() {
                bytes.extend(key);
            }
        }
        let next = word(&bytes, 4);
        links.push(Link { addr, bytes, org });
        addr = next;
    }
    Some(links)
}

fn record(dir: &Path, header: &[u8], slot: usize, links: &[Link], entry: &Link) -> Option<Record> {
    let org = entry.org.clone()?;
    let h = &entry.bytes;
    let (meta_len, body_len) = (word(h, 40) as usize, word(h, 44) as usize);
    let (meta_addr, body_addr) = (word(h, 56), word(h, 60));
    if !(1..=MAX_META).contains(&meta_len)
        || !(1..=MAX_BODY).contains(&body_len)
        || overlaps(meta_addr, body_addr)
        || overlaps(entry.addr, meta_addr)
        || overlaps(entry.addr, body_addr)
        || links
            .iter()
            .any(|l| l.addr != entry.addr && (l.owns(meta_addr) || l.owns(body_addr)))
    {
        return None;
    }

    // Reopen to catch replacement, unlinking, reuse and dirty writes during the scan.
    let current = || {
        let mut index = regular(&dir.join("index"))?;
        let live_header = read(&mut index, 0, header.len())?;
        if live_header != header
            || index.metadata().ok()?.len() < (INDEX_HEADER + 4 * word(header, 28) as usize) as u64
            || word(&read(&mut index, INDEX_HEADER + slot * 4, 4)?, 0) != links.first()?.addr
        {
            return None;
        }
        let mut live = Blocks::new(dir);
        for link in links {
            if live.block(link.addr, 256, 0, link.bytes.len())? != link.bytes {
                return None;
            }
        }
        // A dirty RankingsNode can still be in use even by this index's current owner.
        let node = live.block(word(h, 8), 36, 0, 36)?;
        if word(&node, 24) != entry.addr || word(&node, 28) != 0 || !checksum_ok(&node, 32) {
            return None;
        }
        Some(live)
    };
    let mut files = current()?;
    let meta = files.stream(meta_addr, meta_len)?;
    let body = files.stream(body_addr, body_len)?;
    let mut again = current()?;
    if again.stream(meta_addr, meta_len)? != meta || again.stream(body_addr, body_len)? != body {
        return None;
    }
    current()?;
    Some(Record {
        org,
        meta,
        body,
        modified: None,
    })
}

pub(super) fn records(dir: &Path, cancelled: impl Fn() -> bool) -> Vec<Record> {
    scan(dir, cancelled).unwrap_or_default()
}

fn scan(dir: &Path, cancelled: impl Fn() -> bool) -> Option<Vec<Record>> {
    // The parent validates Claude's profile or partition root and its ancestors.
    if !dir.ends_with("Cache/Cache_Data") {
        return None;
    }
    let mut index = regular(&dir.join("index"))?;
    let header = read(&mut index, 0, 60)?;
    let slots = word(&header, 28) as usize;
    let entries = word(&header, 8) as usize;
    // Offset 32 (crash) is normally 1 while open. Only 56 marks index corruption.
    if word(&header, 0) != 0xc103_cac3
        || !matches!(word(&header, 4), 0x20000 | 0x20001 | 0x30000)
        || word(&header, 56) != 0
        || !(1..=i32::MAX as usize).contains(&entries)
        || !(65536..=1 << 20).contains(&slots)
        || !slots.is_power_of_two()
    {
        return None;
    }
    let table = read(&mut index, INDEX_HEADER, slots * 4)?;
    let mut files = Blocks::new(dir);
    let mut left = entries.min(MAX_VISITS);
    let mut matches = 0;
    let mut out = Vec::new();
    for (slot, bucket) in table.as_chunks::<4>().0.iter().enumerate() {
        if cancelled() {
            return None;
        }
        if left == 0 {
            break;
        }
        let addr = word(bucket, 0);
        if addr == 0 {
            continue;
        }
        let Some(links) = chain(&mut files, addr, slot, slots - 1, &mut left) else {
            continue;
        };
        for entry in links.iter().filter(|l| l.org.is_some()) {
            if matches == MAX_MATCHES {
                return Some(out);
            }
            matches += 1;
            if let Some(record) = record(dir, &header, slot, &links, entry) {
                out.push(record);
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    const URL: &[u8] =
        b"1/0/https://claude.ai/api/organizations/11111111-1111-4111-8111-111111111111/usage";
    const HEAD: u32 = 0xa001_0000;
    const SLOT: usize = 0x5875;
    const ENTRY: usize = BLOCK_HEADER + 256;

    fn put(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn blocks(id: u32, size: u32, n: u32) -> Vec<u8> {
        let mut data = vec![0; BLOCK_HEADER + 32 * size as usize];
        for (i, value) in [0xc104_cac3, 0x20000, id, size, n, 32]
            .into_iter()
            .enumerate()
        {
            put(&mut data, i * 4, value);
        }
        data[80] = (1 << n) - 1;
        data
    }

    struct Fixture {
        root: PathBuf,
        dir: PathBuf,
        index: Vec<u8>,
        ranks: Vec<u8>,
        data: Vec<u8>,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("quotra-block-{}-{name}", std::process::id()));
            fs::create_dir(&root).unwrap();
            let dir = root.join("Cache/Cache_Data");
            fs::create_dir_all(&dir).unwrap();
            let mut index = vec![0; INDEX_HEADER + 4 * 65536];
            for (i, v) in [0xc103_cac3, 0x30000, 2, 0, 0, 7, 0, 65536, 1]
                .into_iter()
                .enumerate()
            {
                put(&mut index, 4 * i, v);
            }
            put(&mut index, INDEX_HEADER + 4 * SLOT, HEAD);
            let mut ranks = blocks(0, 36, 1);
            put(&mut ranks, BLOCK_HEADER + 24, HEAD + 1);
            let mut data = blocks(1, 256, 4);
            put(&mut data, BLOCK_HEADER, SLOT as u32);
            put(&mut data, BLOCK_HEADER + 4, HEAD + 1);
            put(&mut data, BLOCK_HEADER + 20, 1); // evicted predecessor
            let e = &mut data[ENTRY..];
            for (at, v) in [
                (0, 0x8960_5875),
                (8, 0x9000_0000),
                (32, URL.len() as u32),
                (40, 4),
                (44, 2),
                (56, HEAD + 2),
                (60, HEAD + 3),
            ] {
                put(e, at, v);
            }
            e[KEY..KEY + URL.len()].copy_from_slice(URL);
            e[256..260].copy_from_slice(b"meta");
            e[512..514].copy_from_slice(b"{}");
            Self {
                root,
                dir,
                index,
                ranks,
                data,
            }
        }

        fn run(&self) -> Vec<Record> {
            fs::write(self.dir.join("index"), &self.index).unwrap();
            fs::write(self.dir.join("data_0"), &self.ranks).unwrap();
            fs::write(self.dir.join("data_1"), &self.data).unwrap();
            records(&self.dir, || false)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn open_index_only_yields_linked_clean_quota() {
        let mut f = Fixture::new("active");
        let checksum = hash(&f.data[ENTRY..ENTRY + 92]);
        put(&mut f.data, ENTRY + 92, checksum);
        for version in [0x20000, 0x20001, 0x30000] {
            put(&mut f.index, 4, version);
            let records = f.run();
            assert_eq!(records.len(), 1);
            let r = &records[0];
            assert_eq!(r.org, "11111111-1111-4111-8111-111111111111");
            assert_eq!(r.meta, b"meta");
            assert_eq!(r.body, b"{}");
            assert!(r.modified.is_none());
        }
        let mut left = 2;
        let links = chain(&mut Blocks::new(&f.dir), HEAD, SLOT, 65535, &mut left).unwrap();
        put(&mut f.index, 56, 1);
        assert!(f.run().is_empty());
        put(&mut f.index, 56, 0);
        put(&mut f.index, INDEX_HEADER + 4 * SLOT, 0);
        assert!(f.run().is_empty());
        assert!(record(&f.dir, &f.index[..60], SLOT, &links, &links[1]).is_none());
    }

    #[test]
    fn decodes_a_brotli_response_from_a_linked_entry() {
        let mut f = Fixture::new("brotli");
        let now = chrono::Utc::now();
        let meta = crate::claude_desktop::tests::meta(now, "br");
        // Brotli-compressed {"five_hour":{"utilization":0,"resets_at":null}}
        let body = [
            27, 47, 0, 0, 68, 231, 150, 250, 179, 193, 76, 43, 204, 128, 147, 141, 193, 134, 104,
            113, 150, 67, 26, 197, 169, 135, 169, 87, 120, 197, 73, 208, 195, 196, 68, 105, 56,
            168, 55, 164, 108, 169, 205, 163, 64, 126, 204, 254, 7,
        ];
        let entry = &mut f.data[ENTRY..];
        put(entry, 40, meta.len() as u32);
        put(entry, 44, body.len() as u32);
        entry[256..256 + meta.len()].copy_from_slice(&meta);
        entry[512..512 + body.len()].copy_from_slice(&body);
        let records = f.run();
        let snapshot = crate::claude_desktop::response::snapshot(&records[0], now).unwrap();
        assert_eq!(snapshot.primary.unwrap().used, 0.0);
        assert_eq!(
            snapshot.captured_at.unwrap().timestamp_micros(),
            now.timestamp_micros()
        );
        assert!(records.len() == 1 && super::records(&f.dir, || true).is_empty());
    }

    #[test]
    fn stream_size_boundaries_and_external_length() {
        let mut f = Fixture::new("streams");
        fs::write(f.dir.join("data_2"), blocks(2, 1024, 1)).unwrap();
        fs::write(f.dir.join("data_3"), blocks(3, 4096, 4)).unwrap();
        put(&mut f.data, ENTRY + 40, 1024);
        put(&mut f.data, ENTRY + 56, 0xb002_0000);
        put(&mut f.data, ENTRY + 44, 16384);
        put(&mut f.data, ENTRY + 60, 0xc303_0000);
        let results = f.run();
        assert_eq!(results[0].meta.len(), 1024);
        assert_eq!(results[0].body.len(), 16384);
        put(&mut f.data, ENTRY + 44, 16385);
        assert!(f.run().is_empty());
        put(&mut f.data, ENTRY + 60, 0x8000_00ab);
        fs::write(f.dir.join("f_0000ab"), vec![1; 16385]).unwrap();
        assert_eq!(f.run()[0].body.len(), 16385);
        put(&mut f.data, ENTRY + 44, 16386);
        assert!(f.run().is_empty());
    }

    #[test]
    fn rejects_dirty_unallocated_cyclic_or_truncated_entries() {
        let mut f = Fixture::new("invalid");
        for dirty in [7, 8] {
            put(&mut f.ranks, BLOCK_HEADER + 28, dirty);
            assert!(f.run().is_empty());
        }
        put(&mut f.ranks, BLOCK_HEADER + 28, 0);
        for (offset, value) in [
            (56, 1),
            (80, 7),
            (BLOCK_HEADER + 60, HEAD + 3),
            (ENTRY + 4, HEAD),
            (ENTRY + 20, 1),
            (ENTRY + 36, HEAD),
            (ENTRY + 44, 65537),
            (ENTRY + 60, 0xa401_0003),
            (ENTRY + 60, HEAD + 2),
            (ENTRY + 92, 1),
        ] {
            let saved = word(&f.data, offset);
            put(&mut f.data, offset, value);
            assert!(f.run().is_empty(), "offset {offset}");
            put(&mut f.data, offset, saved);
        }
        f.data.truncate(ENTRY + 513);
        assert!(f.run().is_empty());
    }

    #[test]
    fn valid_hash_for_a_different_path_does_not_match() {
        let mut f = Fixture::new("key");
        put(&mut f.index, INDEX_HEADER + 4 * SLOT, 0);
        put(&mut f.index, INDEX_HEADER + 4 * 0x933e, HEAD + 1);
        put(&mut f.data, ENTRY, 0x9e29_933e);
        put(&mut f.data, ENTRY + 32, URL.len() as u32 + 1);
        f.data[ENTRY + KEY + URL.len()] = b'/';
        assert!(f.run().is_empty());
    }
}

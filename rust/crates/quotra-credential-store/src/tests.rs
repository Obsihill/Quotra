//! Synthetic-only model. Its injected failures/interleavings are counterexamples to
//! assumed contracts, not observations about actual Windows behavior.
use super::*;
use std::{
    collections::HashMap,
    sync::{Arc, Barrier, Mutex},
    thread,
};

#[derive(Clone, Copy)]
enum Failure {
    None,
    Before,
    After,
}
#[derive(Default)]
struct State {
    records: HashMap<Provider, Zeroizing<Vec<u8>>>,
    fail_read: bool,
    reads: usize,
    writes: usize,
    deletes: usize,
}
#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);
impl RawReader for Fake {
    fn read(&self, p: Provider) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        let mut s = self.0.lock().unwrap();
        s.reads += 1;
        if s.fail_read {
            return Err(Error::Unavailable);
        }
        Ok(s.records.get(&p).cloned())
    }
}
impl Fake {
    // Synthetic interleaving model, not an observation of Windows behavior.
    fn write(&self, p: Provider, data: &[u8], failure: Failure) -> Result<(), Error> {
        let mut s = self.0.lock().unwrap();
        s.writes += 1;
        if matches!(failure, Failure::Before) {
            return Err(Error::Unavailable);
        }
        s.records.insert(p, Zeroizing::new(data.to_vec()));
        if matches!(failure, Failure::After) {
            return Err(Error::Unavailable);
        }
        Ok(())
    }
    fn delete(&self, p: Provider, failure: Failure) -> Result<(), Error> {
        let mut s = self.0.lock().unwrap();
        s.deletes += 1;
        if matches!(failure, Failure::Before) {
            return Err(Error::Unavailable);
        }
        s.records.remove(&p);
        if matches!(failure, Failure::After) {
            return Err(Error::Unavailable);
        }
        Ok(())
    }
}
fn blob(key: &str) -> Zeroizing<Vec<u8>> {
    let mut bytes = Zeroizing::new(Vec::from(MAGIC));
    bytes.extend_from_slice(key.as_bytes());
    bytes
}
fn observed(r: &Reader<Fake>, p: Provider) -> Option<String> {
    r.load(p).unwrap().map(|v| v.to_string()) // synthetic values only
}

#[test]
fn isolated_targets_and_no_io_until_load() {
    let fake = Fake::default();
    let reader = Reader::new(fake.clone());
    assert_eq!(fake.0.lock().unwrap().reads, 0);
    assert_ne!(
        Provider::CommandCode.target(),
        Provider::OpenCodeGo.target()
    );
    for p in [Provider::CommandCode, Provider::OpenCodeGo] {
        assert!(p.target().starts_with("QuotraRust."));
        assert!(!p.target().contains('\0'));
        assert_eq!(observed(&reader, p), None);
    }
    let s = fake.0.lock().unwrap();
    assert_eq!((s.writes, s.deletes), (0, 0));
}

#[test]
fn injected_create_replace_delete_are_isolated_and_explicit() {
    let fake = Fake::default();
    let r = Reader::new(fake.clone());
    let a = Provider::CommandCode;
    let b = Provider::OpenCodeGo;
    fake.write(a, &blob("synthetic-first"), Failure::None)
        .unwrap();
    fake.write(b, &blob("synthetic-other"), Failure::None)
        .unwrap();
    assert_eq!(observed(&r, a).as_deref(), Some("synthetic-first"));
    fake.write(a, &blob("synthetic-second"), Failure::None)
        .unwrap();
    assert_eq!(observed(&r, a).as_deref(), Some("synthetic-second"));
    assert_eq!(observed(&r, b).as_deref(), Some("synthetic-other"));
    fake.delete(a, Failure::None).unwrap();
    assert_eq!(observed(&r, a), None);
    assert_eq!(observed(&r, b).as_deref(), Some("synthetic-other"));
    let s = fake.0.lock().unwrap();
    assert_eq!((s.writes, s.deletes), (3, 1));
}

#[test]
fn errors_are_not_conflated_with_absence_and_are_redacted() {
    let fake = Fake::default();
    let r = Reader::new(fake.clone());
    fake.0.lock().unwrap().fail_read = true;
    assert!(matches!(
        r.load(Provider::CommandCode),
        Err(Error::Unavailable)
    ));
    fake.0.lock().unwrap().fail_read = false;
    fake.write(
        Provider::CommandCode,
        &blob("synthetic-secret"),
        Failure::None,
    )
    .unwrap();
    let secret = r.load(Provider::CommandCode).unwrap().unwrap();
    assert!(!format!("{secret:?}").contains("synthetic-secret"));
    for e in [Error::Unavailable, Error::Corrupt] {
        let combined = format!("{e:?} {e}");
        assert!(!combined.contains("synthetic-secret"));
        assert!(!combined.contains("QuotraRust"));
    }
}

#[test]
fn rejects_corrupt_and_oversize_without_mutation() {
    let fake = Fake::default();
    let r = Reader::new(fake.clone());
    let p = Provider::CommandCode;
    let cases = [
        vec![],
        b"wrong-format".to_vec(),
        MAGIC.to_vec(),
        [MAGIC, b"  \t"].concat(),
        [MAGIC, &[0xff]].concat(),
        [MAGIC, b"x\0y"].concat(),
        [MAGIC, &vec![b'a'; MAX_BLOB_BYTES]].concat(),
    ];
    for value in cases {
        fake.write(p, &value, Failure::None).unwrap();
        assert!(matches!(r.load(p), Err(Error::Corrupt)));
    }
    let count = fake.0.lock().unwrap().deletes;
    assert_eq!(count, 0);
    let max_key = "k".repeat(MAX_BLOB_BYTES - MAGIC.len());
    fake.write(p, &blob(&max_key), Failure::None).unwrap();
    assert_eq!(r.load(p).unwrap().unwrap().len(), max_key.len());
}

#[test]
fn failure_before_and_after_mutation_prove_error_alone_is_insufficient() {
    let fake = Fake::default();
    let r = Reader::new(fake.clone());
    let p = Provider::CommandCode;
    fake.write(p, &blob("old"), Failure::None).unwrap();
    assert_eq!(
        fake.write(p, &blob("new"), Failure::Before),
        Err(Error::Unavailable)
    );
    assert_eq!(observed(&r, p).as_deref(), Some("old"));
    assert_eq!(
        fake.write(p, &blob("new"), Failure::After),
        Err(Error::Unavailable)
    );
    assert_eq!(observed(&r, p).as_deref(), Some("new"));
    assert_eq!(fake.delete(p, Failure::Before), Err(Error::Unavailable));
    assert_eq!(observed(&r, p).as_deref(), Some("new"));
    assert_eq!(fake.delete(p, Failure::After), Err(Error::Unavailable));
    assert_eq!(observed(&r, p), None);
    assert_eq!(
        fake.write(p, &blob("created"), Failure::After),
        Err(Error::Unavailable)
    );
    assert_eq!(observed(&r, p).as_deref(), Some("created"));
}

#[test]
fn read_then_create_is_not_create_if_absent_under_external_race() {
    let fake = Fake::default();
    let p = Provider::CommandCode;
    let after_read = Arc::new(Barrier::new(2));
    let after_other_write = Arc::new(Barrier::new(2));
    let (worker_fake, a, b) = (fake.clone(), after_read.clone(), after_other_write.clone());
    let worker = thread::spawn(move || {
        let reader = Reader::new(worker_fake.clone());
        assert!(reader.load(p).unwrap().is_none());
        a.wait();
        b.wait();
        worker_fake.write(p, &blob("ours"), Failure::None).unwrap();
    });
    after_read.wait();
    fake.write(p, &blob("concurrent"), Failure::None).unwrap();
    after_other_write.wait();
    worker.join().unwrap();
    assert_eq!(observed(&Reader::new(fake), p).as_deref(), Some("ours"));
}

#[test]
fn read_then_delete_can_remove_a_concurrent_replacement() {
    let fake = Fake::default();
    let p = Provider::OpenCodeGo;
    fake.write(p, &blob("old"), Failure::None).unwrap();
    let a = Arc::new(Barrier::new(2));
    let b = Arc::new(Barrier::new(2));
    let (f, worker_a, worker_b) = (fake.clone(), a.clone(), b.clone());
    let worker = thread::spawn(move || {
        assert_eq!(observed(&Reader::new(f.clone()), p).as_deref(), Some("old"));
        worker_a.wait();
        worker_b.wait();
        f.delete(p, Failure::None).unwrap();
    });
    a.wait();
    fake.write(p, &blob("replacement"), Failure::None).unwrap();
    b.wait();
    worker.join().unwrap();
    assert_eq!(observed(&Reader::new(fake), p), None);
}

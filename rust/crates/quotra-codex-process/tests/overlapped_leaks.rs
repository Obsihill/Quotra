#![cfg(all(windows, feature = "fixture"))]
// A separate test executable avoids concurrent test threads disturbing process
// handle counts. It checks only the observed-abort, successful and specific
// failure paths exercised here on this host, not ambiguous-completion leaks.
use quotra_codex_process::{
    overlapped_fixture::{BudgetedReader, Completion, Direction, Outcome, Pair},
    process::{run_fixture_stdio_owned_until, Launch, Outcome as ProcessOutcome},
};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

fn handles() -> u32 {
    let mut count = 0;
    unsafe {
        GetProcessHandleCount(GetCurrentProcess(), &mut count).unwrap();
    }
    count
}
fn once() {
    let pair = Pair::new(Direction::Read).unwrap();
    let report = pair
        .server
        .perform(
            vec![0; 128],
            Instant::now() + Duration::from_millis(15),
            &AtomicBool::new(false),
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(report.was_pending);
    assert_eq!(report.outcome, Outcome::TimedOut);
    assert_eq!(report.completion, Some(Completion::Aborted));
    drop(pair.client);
}
fn sequential_successes() {
    let mut pair = Pair::new(Direction::Read).unwrap();
    let mut client = std::fs::File::from(pair.client);
    let cancel = AtomicBool::new(false);
    let deadline = Instant::now() + Duration::from_secs(5);
    for _ in 0..40 {
        client.write_all(b"x").unwrap();
        let report = pair
            .server
            .perform_next(vec![0; 1], deadline, &cancel, Duration::from_secs(2))
            .unwrap();
        assert_eq!(report.outcome, Outcome::Completed(b"x".to_vec()));
        assert_eq!(report.completion, Some(Completion::Success(1)));
    }
}
struct CancelOnDrop<'a>(&'a AtomicBool);
impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

// Separate pipe operations overlap; no subprocess or transport is created here.
fn overlapping_observed_abort() {
    let mut input = Pair::new(Direction::Write).unwrap();
    let output = Pair::new(Direction::Read).unwrap();
    let mut output_client = std::fs::File::from(output.client);
    output_client.write_all(&[b'x'; 1000]).unwrap();
    let mut reader = BudgetedReader::new(output.server, 1000, 128).unwrap();
    let cancel = AtomicBool::new(false);
    let pending = AtomicBool::new(false);
    let deadline = Instant::now() + Duration::from_secs(5);
    thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let server = &mut input.server;
        let cancel_ref = &cancel;
        let pending_ref = &pending;
        scope.spawn(move || {
            let result = server.perform_next_with_pending_signal(
                vec![b'x'; 1024 * 1024],
                deadline,
                cancel_ref,
                Duration::from_secs(2),
                pending_ref,
            );
            let _ = tx.send(result);
        });
        let _cancel_on_unwind = CancelOnDrop(&cancel);
        while !pending.load(Ordering::Acquire) && Instant::now() < deadline {
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
            thread::sleep(Duration::from_millis(2));
        }
        assert!(pending.load(Ordering::Acquire));
        while reader.remaining() > 0 {
            let report = reader
                .read_next(deadline, &cancel, Duration::from_secs(2))
                .unwrap();
            let Outcome::Completed(bytes) = report.outcome else {
                panic!("{report:?}")
            };
            assert!(bytes.iter().all(|b| *b == b'x'));
        }
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        cancel.store(true, Ordering::Release);
        let report = rx.recv_timeout(Duration::from_secs(4)).unwrap().unwrap();
        assert!(report.was_pending);
        assert_eq!(report.outcome, Outcome::Cancelled);
        assert_eq!(report.completion, Some(Completion::Aborted));
    });
    assert!(input
        .server
        .perform_next(
            vec![1],
            deadline,
            &AtomicBool::new(false),
            Duration::from_secs(2)
        )
        .is_err());
    drop(input.client);
}

fn failure_paths() {
    // A pending write cancelled against an open client which never reads.
    let pair = Pair::new(Direction::Write).unwrap();
    let report = pair
        .server
        .perform(
            vec![b'x'; 1024 * 1024],
            Instant::now() + Duration::from_millis(15),
            &AtomicBool::new(false),
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(report.was_pending);
    assert_eq!(report.outcome, Outcome::TimedOut);
    assert_eq!(report.completion, Some(Completion::Aborted));
    drop(pair.client);

    // Read failure with a closed peer and budget exhaustion after success.
    let pair = Pair::new(Direction::Read).unwrap();
    let mut reader = BudgetedReader::new(pair.server, 4, 4).unwrap();
    drop(pair.client);
    let deadline = Instant::now() + Duration::from_secs(2);
    let cancel = AtomicBool::new(false);
    assert!(reader
        .read_next(deadline, &cancel, Duration::from_secs(2))
        .is_err());
    assert!(reader
        .read_next(deadline, &cancel, Duration::from_secs(2))
        .is_err());
    drop(reader);

    let pair = Pair::new(Direction::Read).unwrap();
    let mut client = std::fs::File::from(pair.client);
    client.write_all(b"data").unwrap();
    let mut reader = BudgetedReader::new(pair.server, 4, 4).unwrap();
    assert_eq!(
        reader
            .read_next(deadline, &cancel, Duration::from_secs(2))
            .unwrap()
            .outcome,
        Outcome::Completed(b"data".to_vec())
    );
    assert!(reader
        .read_next(deadline, &cancel, Duration::from_secs(2))
        .is_err());
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn owned_launch_paths(dir: &Path) {
    for fail in [false, true] {
        let input = Pair::new(Direction::Write).unwrap();
        let output = Pair::new(Direction::Read).unwrap();
        let sink = OpenOptions::new()
            .read(true)
            .write(true)
            .open("NUL")
            .unwrap();
        let spec = Launch {
            executable: if fail {
                dir.join("missing.exe")
            } else {
                PathBuf::from(env!("CARGO_BIN_EXE_synthetic-codex-process"))
            },
            args: vec!["pipe-silent".into()],
            working_directory: dir.to_path_buf(),
            environment: vec![],
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let cancel = AtomicBool::new(false);
        let result = run_fixture_stdio_owned_until(
            &spec,
            deadline,
            &cancel,
            Duration::from_secs(3),
            [input.client, output.client, sink.into()],
        );
        if fail {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap(), ProcessOutcome::Exited(0));
        }
        assert_eq!(
            output
                .server
                .perform(vec![0; 1], deadline, &cancel, Duration::from_secs(2))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::BrokenPipe
        );
    }
}

#[test]
fn repeated_observed_cancellations_do_not_accumulate_handles() {
    let root = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let scratch = Scratch(root.join(format!("quotra-owned-handle-count-{}", std::process::id())));
    fs::create_dir_all(&scratch.0).unwrap();
    once(); // warm up lazy runtime/DLL resources before the baseline
    sequential_successes();
    failure_paths();
    overlapping_observed_abort();
    owned_launch_paths(&scratch.0);
    let before = handles();
    for _ in 0..30 {
        once();
    }
    for _ in 0..10 {
        sequential_successes();
        failure_paths();
        overlapping_observed_abort();
        owned_launch_paths(&scratch.0);
    }
    let after = handles();
    println!("process handle count after warm-up: {before}; after aborts, reusable reads, overlapping operations and failure paths: {after}");
    assert!(
        after <= before + 2,
        "handle count grew: {before} -> {after}"
    );
}

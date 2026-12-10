#![cfg(all(windows, feature = "fixture"))]
//! Deliberately sequential fixture exercises, NOT a full-duplex transport.
use quotra_codex_process::{
    overlapped_fixture::{BudgetedReader, Completion, Direction, Outcome, Pair, Server},
    process::{
        run_fixture_stdio_owned_until, run_fixture_stdio_until, Launch, Outcome as ProcessOutcome,
    },
    rpc::{Error, Exchange},
};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    io,
    os::windows::io::AsHandle,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

static NEXT: AtomicU64 = AtomicU64::new(0);
const CLEANUP: Duration = Duration::from_secs(3);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let p = root.join("quotra-sequential-fixture").join(format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Own and always join the bounded-polling process launcher, including unwind.
// OS calls themselves have no hard time bound. No background pipe I/O workers.
struct Runner {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<io::Result<ProcessOutcome>>>,
}
impl Runner {
    fn finish(&mut self) -> io::Result<ProcessOutcome> {
        self.stop.store(true, Ordering::Release);
        self.worker
            .take()
            .unwrap()
            .join()
            .expect("launcher panicked")
    }
}
impl Drop for Runner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Fixture {
    input: Server,
    output: Server,
    runner: Runner,
    scratch: Scratch,
    deadline: Instant,
}
impl Fixture {
    fn new(mode: &str, timeout: Duration) -> Self {
        Self::with_retained_ends(mode, timeout, false)
    }
    fn with_retained_ends(mode: &str, timeout: Duration, retain: bool) -> Self {
        let scratch = Scratch::new();
        let input = Pair::new(Direction::Write).unwrap();
        let output = Pair::new(Direction::Read).unwrap();
        let spec = Launch {
            executable: PathBuf::from(env!("CARGO_BIN_EXE_synthetic-codex-process")),
            args: vec![
                mode.into(),
                scratch.0.join("request").into_os_string(),
                scratch.0.join("ready").into_os_string(),
                scratch.0.join("late").into_os_string(),
            ],
            working_directory: scratch.0.clone(),
            environment: vec![],
        };
        let deadline = Instant::now() + timeout;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = thread::spawn(move || {
            let sink = OpenOptions::new().read(true).write(true).open("NUL")?;
            if retain {
                run_fixture_stdio_until(
                    &spec,
                    deadline,
                    &flag,
                    CLEANUP,
                    [
                        input.client.as_handle(),
                        output.client.as_handle(),
                        sink.as_handle(),
                    ],
                )
            } else {
                run_fixture_stdio_owned_until(
                    &spec,
                    deadline,
                    &flag,
                    CLEANUP,
                    [input.client, output.client, sink.into()],
                )
            }
        });
        Self {
            input: input.server,
            output: output.server,
            runner: Runner {
                stop,
                worker: Some(worker),
            },
            scratch,
            deadline,
        }
    }
    fn exchange(&mut self, cancel: &AtomicBool) -> Exchange {
        let mut e = Exchange::new(&json!({"id":1,"method":"fixture"}), self.deadline, 128).unwrap();
        while !e.pending_write(cancel).unwrap().is_empty() {
            // Intentionally small requests, accounting for actual short completions.
            let bytes = e.pending_write(cancel).unwrap();
            let chunk = bytes[..bytes.len().min(3)].to_vec();
            let r = self
                .input
                .perform_next(chunk, self.deadline, cancel, CLEANUP)
                .unwrap();
            let Outcome::Completed(written) = r.outcome else {
                panic!("write: {r:?}")
            };
            e.wrote(written.len(), cancel).unwrap();
        }
        e
    }
    fn read(
        &mut self,
        n: usize,
        cancel: &AtomicBool,
    ) -> quotra_codex_process::overlapped_fixture::Report {
        self.output
            .perform_next(vec![0; n], self.deadline, cancel, CLEANUP)
            .unwrap()
    }
}
fn wait_marker(path: &Path) {
    let until = Instant::now() + Duration::from_secs(5);
    while !path.exists() && Instant::now() < until {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(path.exists(), "missing marker {path:?}");
}

#[test]
fn one_child_request_and_fragmented_response_with_shared_deadline() {
    let mut f = Fixture::new("ov-rpc-fragmented", Duration::from_secs(5));
    let cancel = AtomicBool::new(false);
    let mut e = f.exchange(&cancel);
    let mut reads = 0;
    while e.result(&cancel).unwrap().is_none() {
        let r = f.read(3, &cancel);
        let Outcome::Completed(bytes) = r.outcome else {
            panic!("read: {r:?}")
        };
        assert!(!bytes.is_empty() && bytes.len() <= 3);
        assert_eq!(e.receive(&bytes, &cancel).unwrap(), bytes.len());
        reads += 1;
    }
    assert!(reads > 1);
    assert_eq!(e.result(&cancel).unwrap(), Some(&json!(42)));
    assert!(f.scratch.0.join("request").exists());
    assert!(matches!(
        f.runner.finish().unwrap(),
        ProcessOutcome::Cancelled | ProcessOutcome::Exited(0)
    ));
}

#[test]
fn flood_rejected_at_frame_limit_and_child_cleaned() {
    let mut f = Fixture::new("ov-rpc-flood", Duration::from_secs(5));
    let cancel = AtomicBool::new(false);
    let mut e = f.exchange(&cancel);
    let mut total = 0;
    loop {
        let r = f.read(16, &cancel);
        let Outcome::Completed(bytes) = r.outcome else {
            panic!("read: {r:?}")
        };
        assert!(!bytes.is_empty());
        total += bytes.len();
        match e.receive(&bytes, &cancel) {
            Ok(_) => {}
            Err(Error::FrameTooLarge) => break,
            other => panic!("unexpected: {other:?}"),
        }
    }
    assert!(total <= 128 + 16);
    assert!(matches!(
        f.runner.finish().unwrap(),
        ProcessOutcome::Cancelled | ProcessOutcome::Exited(0)
    ));
}

#[test]
fn notification_flood_stops_at_aggregate_budget_not_per_frame_limit() {
    let mut f = Fixture::new("ov-rpc-notifications", Duration::from_secs(8));
    let cancel = AtomicBool::new(false);
    let mut e = f.exchange(&cancel);
    let mut reader = BudgetedReader::new(f.output, 127, 16).unwrap();
    let mut total = 0;
    while reader.remaining() > 0 {
        let r = reader.read_next(f.deadline, &cancel, CLEANUP).unwrap();
        let Outcome::Completed(bytes) = r.outcome else {
            panic!("read: {r:?}")
        };
        assert!(!bytes.is_empty() && bytes.len() <= 16);
        total += bytes.len();
        assert_eq!(e.receive(&bytes, &cancel).unwrap(), bytes.len());
        assert_eq!(e.result(&cancel).unwrap(), None);
    }
    assert_eq!(total, 127);
    assert!(reader
        .read_next(f.deadline, &cancel, CLEANUP)
        .unwrap_err()
        .to_string()
        .contains("budget exhausted"));
    assert!(reader.read_next(f.deadline, &cancel, CLEANUP).is_err());
    assert_eq!(f.runner.finish().unwrap(), ProcessOutcome::Cancelled);
}

#[test]
fn partial_frame_then_stall_times_out_with_observed_abort_and_poison() {
    let mut f = Fixture::new("ov-rpc-partial-hang", Duration::from_millis(900));
    let cancel = AtomicBool::new(false);
    let mut e = f.exchange(&cancel);
    let r = f.read(16, &cancel);
    let Outcome::Completed(bytes) = r.outcome else {
        panic!("read: {r:?}")
    };
    assert_eq!(bytes, b"{\"id\":1");
    e.receive(&bytes, &cancel).unwrap();
    let r = f.read(16, &cancel);
    assert!(r.was_pending);
    assert_eq!(r.outcome, Outcome::TimedOut);
    assert_eq!(r.completion, Some(Completion::Aborted));
    assert!(f
        .output
        .perform_next(vec![0; 1], f.deadline, &cancel, CLEANUP)
        .is_err());
    assert_eq!(e.result(&cancel), Err(Error::Timeout));
    assert!(matches!(
        f.runner.finish().unwrap(),
        ProcessOutcome::TimedOut | ProcessOutcome::Cancelled
    ));
}

#[test]
fn cancellation_of_pending_partial_frame_observes_abort() {
    let mut f = Fixture::new("ov-rpc-partial-hang", Duration::from_secs(5));
    let cancel = Arc::new(AtomicBool::new(false));
    let mut e = f.exchange(&cancel);
    let r = f.read(16, &cancel);
    let Outcome::Completed(bytes) = r.outcome else {
        panic!("read: {r:?}")
    };
    e.receive(&bytes, &cancel).unwrap();
    let flag = cancel.clone();
    let r = thread::scope(|scope| {
        let notifier = scope.spawn(move || {
            thread::sleep(Duration::from_millis(100));
            flag.store(true, Ordering::Release);
        });
        let r = f.read(16, &cancel);
        notifier.join().unwrap();
        r
    });
    assert!(r.was_pending);
    assert_eq!(r.outcome, Outcome::Cancelled);
    assert_eq!(r.completion, Some(Completion::Aborted));
    assert_eq!(e.result(&cancel), Err(Error::Cancelled));
    assert_eq!(f.runner.finish().unwrap(), ProcessOutcome::Cancelled);
}

#[test]
fn same_child_hung_write_is_aborted_and_pipe_poisoned() {
    let mut f = Fixture::new("ov-hang", Duration::from_secs(2));
    wait_marker(&f.scratch.0.join("request"));
    let cancel = AtomicBool::new(false);
    let r = f
        .input
        .perform_next(vec![b'x'; 1024 * 1024], f.deadline, &cancel, CLEANUP)
        .unwrap();
    assert!(r.was_pending);
    assert_eq!(r.outcome, Outcome::TimedOut);
    assert_eq!(r.completion, Some(Completion::Aborted));
    assert!(f
        .input
        .perform_next(vec![1], f.deadline, &cancel, CLEANUP)
        .is_err());
    assert!(matches!(
        f.runner.finish().unwrap(),
        ProcessOutcome::TimedOut | ProcessOutcome::Cancelled
    ));
}

#[test]
fn sequential_probe_times_out_when_child_floods_without_reading() {
    let mut f = Fixture::new("pipe-flood", Duration::from_secs(2));
    wait_marker(&f.scratch.0.join("request"));
    let cancel = AtomicBool::new(false);
    let r = f
        .input
        .perform_next(vec![b'x'; 1024 * 1024], f.deadline, &cancel, CLEANUP)
        .unwrap();
    assert!(r.was_pending);
    assert_eq!(r.outcome, Outcome::TimedOut);
    assert_eq!(r.completion, Some(Completion::Aborted));
    assert!(matches!(
        f.runner.finish().unwrap(),
        ProcessOutcome::TimedOut | ProcessOutcome::Cancelled
    ));
}

#[test]
fn cancelled_blocked_stdin_then_bounded_diagnostic_read_of_flood() {
    let mut f = Fixture::new("pipe-flood", Duration::from_secs(8));
    wait_marker(&f.scratch.0.join("request"));
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let r = thread::scope(|scope| {
        let notifier = scope.spawn(move || {
            thread::sleep(Duration::from_millis(100));
            flag.store(true, Ordering::Release);
        });
        let r = f
            .input
            .perform_next(vec![b'x'; 1024 * 1024], f.deadline, &cancel, CLEANUP)
            .unwrap();
        notifier.join().unwrap();
        r
    });
    assert!(r.was_pending);
    assert_eq!(r.outcome, Outcome::Cancelled);
    assert_eq!(r.completion, Some(Completion::Aborted));
    assert!(f
        .input
        .perform_next(vec![1], f.deadline, &AtomicBool::new(false), CLEANUP)
        .is_err());

    // Post-cancel diagnostic only; stdout was not serviced during the write.
    let mut reader = BudgetedReader::new(f.output, 1000, 128).unwrap();
    let diagnostic_cancel = AtomicBool::new(false);
    let mut received = 0;
    while reader.remaining() > 0 {
        let r = reader
            .read_next(f.deadline, &diagnostic_cancel, CLEANUP)
            .unwrap();
        let Outcome::Completed(bytes) = r.outcome else {
            panic!("read: {r:?}")
        };
        assert!(bytes.iter().all(|b| *b == b'x'));
        received += bytes.len();
    }
    assert_eq!(received, 1000);
    assert!(reader
        .read_next(f.deadline, &diagnostic_cancel, CLEANUP)
        .is_err());
    assert_eq!(f.runner.finish().unwrap(), ProcessOutcome::Cancelled);
}

// The scoped writer cannot be detached, including during test unwinding.
struct CancelOnDrop<'a>(&'a AtomicBool);
impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[test]
fn owned_child_ends_allow_eof_while_child_and_job_stay_alive() {
    let mut f = Fixture::new("ov-close-stdout-handshake", Duration::from_secs(12));
    wait_marker(&f.scratch.0.join("request"));
    let cancel = AtomicBool::new(false);
    let err = f
        .output
        .perform_next(
            vec![0; 1],
            Instant::now() + Duration::from_secs(3),
            &cancel,
            CLEANUP,
        )
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    assert!(!f.runner.worker.as_ref().unwrap().is_finished());

    // A post-EOF round trip proves the exact child still executes; the launcher
    // and its job remain alive throughout, and the child was not terminated.
    let sent = f
        .input
        .perform_next(vec![b'x'], f.deadline, &cancel, CLEANUP)
        .unwrap();
    assert_eq!(sent.outcome, Outcome::Completed(vec![b'x']));
    wait_marker(&f.scratch.0.join("ready"));
    assert_eq!(
        fs::read(f.scratch.0.join("ready")).unwrap(),
        b"alive after EOF"
    );
    assert!(!f.runner.worker.as_ref().unwrap().is_finished());
    assert!(f
        .output
        .perform_next(vec![0; 1], f.deadline, &cancel, CLEANUP)
        .unwrap_err()
        .to_string()
        .contains("poisoned"));
    assert_eq!(f.runner.finish().unwrap(), ProcessOutcome::Cancelled);
}

#[test]
fn owned_ends_close_on_create_failure_pre_cancel_and_expiry() {
    let scratch = Scratch::new();
    for scenario in ["missing executable", "pre-cancel", "expired"] {
        let input = Pair::new(Direction::Write).unwrap();
        let output = Pair::new(Direction::Read).unwrap();
        let sink = OpenOptions::new()
            .read(true)
            .write(true)
            .open("NUL")
            .unwrap();
        let spec = Launch {
            executable: scratch.0.join("nonexistent-fixture.exe"),
            args: vec![],
            working_directory: scratch.0.clone(),
            environment: vec![],
        };
        let deadline = if scenario == "expired" {
            Instant::now()
        } else {
            Instant::now() + Duration::from_secs(5)
        };
        let result = run_fixture_stdio_owned_until(
            &spec,
            deadline,
            &AtomicBool::new(scenario == "pre-cancel"),
            CLEANUP,
            [input.client, output.client, sink.into()],
        );
        match scenario {
            "missing executable" => assert!(result.is_err()),
            "pre-cancel" => assert_eq!(result.unwrap(), ProcessOutcome::Cancelled),
            "expired" => assert_eq!(result.unwrap(), ProcessOutcome::TimedOut),
            _ => unreachable!(),
        }
        let probe_deadline = Instant::now() + Duration::from_secs(2);
        let cancel = AtomicBool::new(false);
        let err = output
            .server
            .perform(vec![0; 1], probe_deadline, &cancel, CLEANUP)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe, "{scenario}");
        assert!(
            input
                .server
                .perform(vec![b'x'], probe_deadline, &cancel, CLEANUP)
                .is_err(),
            "{scenario}"
        );
    }
}

#[test]
fn owned_ends_pending_read_cancels_before_job_teardown() {
    let mut f = Fixture::new("ov-hang", Duration::from_secs(12));
    wait_marker(&f.scratch.0.join("request"));
    let cancel = AtomicBool::new(false);
    let pending = AtomicBool::new(false);
    let deadline = f.deadline;
    let report = thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let output = &mut f.output;
        let pending_ref = &pending;
        let cancel_ref = &cancel;
        scope.spawn(move || {
            let result = output.perform_next_with_pending_signal(
                vec![0; 1],
                deadline,
                cancel_ref,
                CLEANUP,
                pending_ref,
            );
            let _ = tx.send(result);
        });
        let _cancel_on_unwind = CancelOnDrop(&cancel);
        let until = Instant::now() + Duration::from_secs(5);
        while !pending.load(Ordering::Acquire) && Instant::now() < until {
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
            thread::sleep(Duration::from_millis(2));
        }
        assert!(pending.load(Ordering::Acquire));
        assert!(!f.runner.worker.as_ref().unwrap().is_finished());
        cancel.store(true, Ordering::Release);
        rx.recv_timeout(CLEANUP + Duration::from_secs(2))
            .unwrap()
            .unwrap()
    });
    assert_eq!(report.outcome, Outcome::Cancelled);
    assert_eq!(report.completion, Some(Completion::Aborted));
    assert!(!f.runner.worker.as_ref().unwrap().is_finished());
    assert_eq!(f.runner.finish().unwrap(), ProcessOutcome::Cancelled);
}

#[test]
fn owned_ends_close_stdout_after_job_teardown() {
    let mut f = Fixture::new("ov-hang", Duration::from_secs(12));
    wait_marker(&f.scratch.0.join("request"));
    assert!(!f.runner.worker.as_ref().unwrap().is_finished());
    assert_eq!(f.runner.finish().unwrap(), ProcessOutcome::Cancelled);
    let err = f
        .output
        .perform_next(
            vec![0; 1],
            Instant::now() + Duration::from_secs(3),
            &AtomicBool::new(false),
            CLEANUP,
        )
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
}

#[test]
fn owned_runner_drop_on_unwind_joins_and_closes_child_stdout() {
    let f = Fixture::new("ov-hang", Duration::from_secs(12));
    wait_marker(&f.scratch.0.join("request"));
    let Fixture {
        mut output, runner, ..
    } = f;
    // The runner is consumed during unwind and is never reused afterward.
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _runner = runner;
        panic!("synthetic test unwind");
    }));
    assert!(unwind.is_err());
    let err = output
        .perform_next(
            vec![0; 1],
            Instant::now() + Duration::from_secs(3),
            &AtomicBool::new(false),
            CLEANUP,
        )
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
}

#[test]
fn retained_parent_stdout_end_suppresses_child_close_until_launcher_returns() {
    let mut f = Fixture::with_retained_ends("ov-close-stdout-hang", Duration::from_secs(12), true);
    wait_marker(&f.scratch.0.join("request"));
    assert_eq!(
        fs::read(f.scratch.0.join("request")).unwrap(),
        b"stdout closed"
    );
    assert!(!f.runner.worker.as_ref().unwrap().is_finished());

    let pending = AtomicBool::new(false);
    let cancel = AtomicBool::new(false);
    let deadline = f.deadline;
    let result = thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let output = &mut f.output;
        let pending_ref = &pending;
        let cancel_ref = &cancel;
        scope.spawn(move || {
            let result = output.perform_next_with_pending_signal(
                vec![0; 1],
                deadline,
                cancel_ref,
                CLEANUP,
                pending_ref,
            );
            let _ = tx.send(result);
        });
        let _cancel_on_unwind = CancelOnDrop(&cancel);
        let until = Instant::now() + Duration::from_secs(5);
        while !pending.load(Ordering::Acquire) && Instant::now() < until {
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
            thread::sleep(Duration::from_millis(2));
        }
        assert!(
            pending.load(Ordering::Acquire),
            "read never reported IO_PENDING"
        );
        // The child explicitly closed stdout, yet the launcher still owns the
        // parent client handle, so a read cannot observe the pipe closure.
        assert!(!f.runner.worker.as_ref().unwrap().is_finished());
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert_eq!(f.runner.finish().unwrap(), ProcessOutcome::Cancelled);
        rx.recv_timeout(CLEANUP + Duration::from_secs(2)).unwrap()
    });
    // Launcher return drops the last fixture-side writer, so the same pending
    // read reports a broken pipe (not a fabricated EOF or cancelled read).
    let err = result.unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    assert!(err.to_string().contains("BrokenPipe"));
    assert!(f
        .output
        .perform_next(vec![0; 1], deadline, &cancel, CLEANUP)
        .unwrap_err()
        .to_string()
        .contains("poisoned"));
}

#[test]
fn fixture_drains_bounded_flood_while_large_write_is_pending_then_cancels() {
    let mut f = Fixture::new("pipe-flood", Duration::from_secs(12));
    wait_marker(&f.scratch.0.join("request"));
    let cancel = AtomicBool::new(false);
    let pending = AtomicBool::new(false);
    let mut reader = BudgetedReader::new(f.output, 1000, 128).unwrap();
    let deadline = f.deadline;
    let report = thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let input = &mut f.input;
        let cancel_ref = &cancel;
        let pending_ref = &pending;
        scope.spawn(move || {
            let result = input.perform_next_with_pending_signal(
                vec![b'x'; 1024 * 1024],
                deadline,
                cancel_ref,
                CLEANUP,
                pending_ref,
            );
            let _ = tx.send(result);
        });
        let _cancel_on_unwind = CancelOnDrop(&cancel);
        let wait_until = Instant::now() + Duration::from_secs(5);
        while !pending.load(Ordering::Acquire) && Instant::now() < wait_until {
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
            thread::sleep(Duration::from_millis(2));
        }
        assert!(
            pending.load(Ordering::Acquire),
            "write never reported IO_PENDING"
        );
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        let mut received = 0;
        while reader.remaining() > 0 {
            let r = reader.read_next(deadline, &cancel, CLEANUP).unwrap();
            let Outcome::Completed(bytes) = r.outcome else {
                panic!("read: {r:?}")
            };
            assert!(bytes.iter().all(|b| *b == b'x'));
            received += bytes.len();
        }
        assert_eq!(received, 1000);
        assert!(reader.read_next(deadline, &cancel, CLEANUP).is_err());
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        cancel.store(true, Ordering::Release);
        rx.recv_timeout(CLEANUP + Duration::from_secs(2))
            .expect("writer did not return after cancellation")
            .unwrap()
    });
    assert!(report.was_pending);
    assert_eq!(report.outcome, Outcome::Cancelled);
    assert_eq!(report.completion, Some(Completion::Aborted));
    assert!(f
        .input
        .perform_next(vec![1], deadline, &AtomicBool::new(false), CLEANUP)
        .is_err());
    assert_eq!(f.runner.finish().unwrap(), ProcessOutcome::Cancelled);
}

#[test]
fn same_child_exchange_cleanup_terminates_its_descendant() {
    let mut f = Fixture::new("ov-rpc-tree", Duration::from_secs(8));
    let cancel = AtomicBool::new(false);
    let mut e = f.exchange(&cancel);
    while e.result(&cancel).unwrap().is_none() {
        let r = f.read(16, &cancel);
        let Outcome::Completed(bytes) = r.outcome else {
            panic!("read: {r:?}")
        };
        e.receive(&bytes, &cancel).unwrap();
    }
    assert_eq!(e.result(&cancel).unwrap(), Some(&json!(42)));
    wait_marker(&f.scratch.0.join("ready"));
    assert_eq!(f.runner.finish().unwrap(), ProcessOutcome::Cancelled);
    thread::sleep(Duration::from_millis(2000));
    assert!(!f.scratch.0.join("late").exists());
}

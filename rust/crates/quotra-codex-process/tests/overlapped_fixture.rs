#![cfg(all(windows, feature = "fixture"))]
use quotra_codex_process::{
    overlapped_fixture::{BudgetedReader, Completion, Direction, Outcome, Pair, MAX_READER_BYTES},
    process::{run_fixture_stdio, Launch, Outcome as ProcessOutcome},
    rpc::Exchange,
};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::windows::io::{AsHandle, OwnedHandle},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = root.join("quotra-overlapped-fixture").join(format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn launch(&self, mode: &str, marker: &Path) -> Launch {
        Launch {
            executable: PathBuf::from(env!("CARGO_BIN_EXE_synthetic-codex-process")),
            args: vec![mode.into(), marker.as_os_str().into()],
            working_directory: self.0.clone(),
            environment: vec![],
        }
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn wait_marker(path: &Path) {
    let until = Instant::now() + Duration::from_secs(5);
    while !path.exists() && Instant::now() < until {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(path.exists(), "fixture marker missing: {path:?}");
}
fn spawn(
    spec: Launch,
    client: OwnedHandle,
    direction: Direction,
) -> (Arc<AtomicBool>, JoinHandle<std::io::Result<ProcessOutcome>>) {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let worker = thread::spawn(move || {
        let sink = OpenOptions::new().read(true).write(true).open("NUL")?;
        let handles = match direction {
            Direction::Read => [sink.as_handle(), client.as_handle(), sink.as_handle()],
            Direction::Write => [client.as_handle(), sink.as_handle(), sink.as_handle()],
        };
        run_fixture_stdio(
            &spec,
            Duration::from_secs(10),
            &flag,
            Duration::from_secs(3),
            handles,
        )
    });
    (stop, worker)
}
fn stop(
    stop: Arc<AtomicBool>,
    worker: JoinHandle<std::io::Result<ProcessOutcome>>,
) -> ProcessOutcome {
    stop.store(true, Ordering::Release);
    worker.join().unwrap().unwrap()
}

#[test]
fn synthetic_child_transfers_one_overlapped_read_and_write() {
    let s = Scratch::new();
    let marker = s.0.join("received");
    // Two separate synthetic children, not a bidirectional process transport.
    let deadline = Instant::now() + Duration::from_secs(5);
    let cancel = AtomicBool::new(false);
    let mut exchange =
        Exchange::new(&json!({"id": 1, "method": "fixture"}), deadline, 128).unwrap();
    let request = exchange.pending_write(&cancel).unwrap().to_vec();
    let pair = Pair::new(Direction::Write).unwrap();
    let (stop_flag, worker) = spawn(
        s.launch("ov-consume", &marker),
        pair.client,
        Direction::Write,
    );
    let report = pair
        .server
        .perform(request.clone(), deadline, &cancel, Duration::from_secs(2))
        .unwrap();
    wait_marker(&marker);
    let child = stop(stop_flag, worker);
    assert!(matches!(
        child,
        ProcessOutcome::Exited(0) | ProcessOutcome::Cancelled
    ));
    assert_eq!(report.outcome, Outcome::Completed(request.clone()));
    assert_eq!(report.completion, Some(Completion::Success(request.len())));
    exchange.wrote(request.len(), &cancel).unwrap();

    let pair = Pair::new(Direction::Read).unwrap();
    let (stop_flag, worker) = spawn(s.launch("ov-emit", &marker), pair.client, Direction::Read);
    let report = pair
        .server
        .perform(vec![0; 128], deadline, &cancel, Duration::from_secs(2))
        .unwrap();
    let child = stop(stop_flag, worker);
    assert!(matches!(
        child,
        ProcessOutcome::Exited(0) | ProcessOutcome::Cancelled
    ));
    let Outcome::Completed(bytes) = report.outcome else {
        panic!("unexpected report")
    };
    assert_eq!(bytes, b"{\"id\":1,\"result\":42}\n");
    assert_eq!(exchange.receive(&bytes, &cancel).unwrap(), bytes.len());
    assert_eq!(exchange.result(&cancel).unwrap(), Some(&json!(42)));
}

#[test]
fn hung_child_pending_write_times_out_and_observes_abort() {
    let s = Scratch::new();
    let marker = s.0.join("ready");
    let pair = Pair::new(Direction::Write).unwrap();
    let (stop_flag, worker) = spawn(s.launch("ov-hang", &marker), pair.client, Direction::Write);
    wait_marker(&marker);
    let report = pair.server.perform(
        vec![b'x'; 1024 * 1024],
        Instant::now() + Duration::from_millis(150),
        &AtomicBool::new(false),
        Duration::from_secs(3),
    );
    let child = stop(stop_flag, worker);
    let report = report.unwrap();
    assert_eq!(child, ProcessOutcome::Cancelled);
    assert!(report.was_pending);
    assert_eq!(report.outcome, Outcome::TimedOut);
    assert_eq!(report.completion, Some(Completion::Aborted));
}

#[test]
fn hung_child_pending_read_cancels_and_observes_abort() {
    let s = Scratch::new();
    let marker = s.0.join("ready");
    let pair = Pair::new(Direction::Read).unwrap();
    let (stop_flag, worker) = spawn(s.launch("ov-hang", &marker), pair.client, Direction::Read);
    wait_marker(&marker);
    let flag = Arc::new(AtomicBool::new(false));
    let notifier_flag = flag.clone();
    let notifier = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        notifier_flag.store(true, Ordering::Release);
    });
    let report = pair.server.perform(
        vec![0; 4096],
        Instant::now() + Duration::from_secs(5),
        &flag,
        Duration::from_secs(3),
    );
    notifier.join().unwrap();
    let child = stop(stop_flag, worker);
    let report = report.unwrap();
    assert_eq!(child, ProcessOutcome::Cancelled);
    assert!(report.was_pending);
    assert_eq!(report.outcome, Outcome::Cancelled);
    assert_eq!(report.completion, Some(Completion::Aborted));
}

#[test]
fn output_flood_is_read_in_bounded_chunk_and_child_is_cleaned() {
    let s = Scratch::new();
    let marker = s.0.join("ready");
    let pair = Pair::new(Direction::Read).unwrap();
    let (stop_flag, worker) = spawn(
        s.launch("pipe-flood", &marker),
        pair.client,
        Direction::Read,
    );
    wait_marker(&marker);
    let report = pair.server.perform(
        vec![0; 4096],
        Instant::now() + Duration::from_secs(3),
        &AtomicBool::new(false),
        Duration::from_secs(2),
    );
    let child = stop(stop_flag, worker);
    let report = report.unwrap();
    // Closing the one-shot read end can itself make the flooding child exit.
    assert!(matches!(
        child,
        ProcessOutcome::Exited(0) | ProcessOutcome::Cancelled
    ));
    match report.outcome {
        Outcome::Completed(bytes) => {
            assert!(!bytes.is_empty());
            assert!(bytes.len() <= 4096);
            assert!(bytes.iter().all(|b| *b == b'x'));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn pre_cancel_and_expired_deadline_start_no_operation() {
    for (cancel, expected) in [(true, Outcome::Cancelled), (false, Outcome::TimedOut)] {
        let pair = Pair::new(Direction::Read).unwrap();
        let report = pair
            .server
            .perform(
                vec![0; 1],
                Instant::now(),
                &AtomicBool::new(cancel),
                Duration::from_secs(1),
            )
            .unwrap();
        assert_eq!(report.outcome, expected);
        assert!(!report.was_pending);
        assert_eq!(report.completion, None);
    }
}

#[test]
fn reusable_server_remains_poisoned_even_for_consuming_perform() {
    let mut pair = Pair::new(Direction::Read).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let report = pair
        .server
        .perform_next(
            vec![0; 1],
            deadline,
            &AtomicBool::new(true),
            Duration::from_secs(1),
        )
        .unwrap();
    assert_eq!(report.outcome, Outcome::Cancelled);
    assert_eq!(report.completion, None);
    let err = pair
        .server
        .perform(
            vec![0; 1],
            deadline,
            &AtomicBool::new(false),
            Duration::from_secs(1),
        )
        .unwrap_err();
    assert!(err.to_string().contains("poisoned"));
}

#[test]
fn pending_signal_only_reports_actual_pending_issue() {
    let deadline = Instant::now() + Duration::from_secs(3);
    let signal = AtomicBool::new(false);
    let mut pair = Pair::new(Direction::Read).unwrap();
    let report = pair
        .server
        .perform_next_with_pending_signal(
            vec![0; 1],
            deadline,
            &AtomicBool::new(true),
            Duration::from_secs(1),
            &signal,
        )
        .unwrap();
    assert_eq!(report.outcome, Outcome::Cancelled);
    assert!(!signal.load(Ordering::Acquire));
    assert!(pair
        .server
        .perform_next_with_pending_signal(
            vec![0; 1],
            deadline,
            &AtomicBool::new(false),
            Duration::from_secs(1),
            &signal,
        )
        .is_err());
    assert!(!signal.load(Ordering::Acquire));

    let mut pair = Pair::new(Direction::Read).unwrap();
    let mut client = std::fs::File::from(pair.client);
    client.write_all(b"x").unwrap();
    let report = pair
        .server
        .perform_next_with_pending_signal(
            vec![0; 1],
            deadline,
            &AtomicBool::new(false),
            Duration::from_secs(1),
            &signal,
        )
        .unwrap();
    assert_eq!(report.outcome, Outcome::Completed(b"x".to_vec()));
    assert_eq!(signal.load(Ordering::Acquire), report.was_pending);
}

#[test]
fn budgeted_reader_enforces_bounds_and_charges_unparsed_suffix() {
    let pair = Pair::new(Direction::Read).unwrap();
    let mut client = std::fs::File::from(pair.client);
    client.write_all(b"abcdefgh").unwrap();
    let mut reader = BudgetedReader::new(pair.server, 5, 3).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let cancel = AtomicBool::new(false);
    let first = reader
        .read_next(deadline, &cancel, Duration::from_secs(2))
        .unwrap();
    assert_eq!(first.outcome, Outcome::Completed(b"abc".to_vec()));
    assert_eq!(reader.remaining(), 2);
    let second = reader
        .read_next(deadline, &cancel, Duration::from_secs(2))
        .unwrap();
    assert_eq!(second.outcome, Outcome::Completed(b"de".to_vec()));
    assert_eq!(reader.remaining(), 0);
    for _ in 0..2 {
        assert!(reader
            .read_next(deadline, &cancel, Duration::from_secs(2))
            .unwrap_err()
            .to_string()
            .contains("budget exhausted"));
    }
}

#[test]
fn budgeted_reader_rejects_invalid_options_and_stays_poisoned_after_failures() {
    for (direction, budget, chunk) in [
        (Direction::Read, 0, 1),
        (Direction::Read, MAX_READER_BYTES + 1, 1),
        (Direction::Read, 1, 0),
        (Direction::Read, 1, 1024 * 1024 + 1),
        (Direction::Write, 1, 1),
    ] {
        let pair = Pair::new(direction).unwrap();
        assert!(
            matches!(BudgetedReader::new(pair.server, budget, chunk), Err(e) if e.kind() == std::io::ErrorKind::InvalidInput)
        );
    }
    let pair = Pair::new(Direction::Read).unwrap();
    let mut reader = BudgetedReader::new(pair.server, 10, 10).unwrap();
    let cancel = AtomicBool::new(false);
    let r = reader
        .read_next(
            Instant::now() + Duration::from_millis(50),
            &cancel,
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(r.was_pending);
    assert_eq!(r.outcome, Outcome::TimedOut);
    assert_eq!(r.completion, Some(Completion::Aborted));
    assert_eq!(reader.remaining(), 10);
    assert!(reader
        .read_next(
            Instant::now() + Duration::from_secs(2),
            &cancel,
            Duration::from_secs(2)
        )
        .unwrap_err()
        .to_string()
        .contains("poisoned"));
    drop(pair.client);

    let pair = Pair::new(Direction::Read).unwrap();
    let mut reader = BudgetedReader::new(pair.server, 10, 10).unwrap();
    drop(pair.client);
    let deadline = Instant::now() + Duration::from_secs(2);
    assert!(reader
        .read_next(deadline, &cancel, Duration::from_secs(2))
        .is_err());
    assert!(reader
        .read_next(deadline, &cancel, Duration::from_secs(2))
        .unwrap_err()
        .to_string()
        .contains("poisoned"));
}

#[test]
fn rejects_empty_and_oversize_buffers_before_issuing_io() {
    for size in [0, 1024 * 1024 + 1] {
        let pair = Pair::new(Direction::Read).unwrap();
        let error = pair
            .server
            .perform(
                vec![0; size],
                Instant::now() + Duration::from_secs(2),
                &AtomicBool::new(false),
                Duration::from_secs(1),
            )
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }
}

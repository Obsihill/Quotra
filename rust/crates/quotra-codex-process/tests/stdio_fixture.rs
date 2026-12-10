#![cfg(all(windows, feature = "fixture"))]

use quotra_codex_process::{
    process::{run_fixture_stdio, Launch, Outcome},
    rpc::{deadline_after, Exchange},
};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, AtomicU64, Ordering}, Arc},
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{BOOL, PCWSTR},
    Win32::{
        Foundation::{GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Security::SECURITY_ATTRIBUTES,
        System::Threading::{CreateEventW, WaitForSingleObject},
    },
};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::var_os("TMPDIR").map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = root.join("quotra-codex-stdio-tests").join(format!(
            "{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn launch(&self, mode: &str, arg: impl Into<std::ffi::OsString>) -> Launch {
        Launch {
            executable: PathBuf::from(env!("CARGO_BIN_EXE_synthetic-codex-process")),
            args: vec![mode.into(), arg.into()],
            working_directory: self.0.clone(),
            environment: vec![],
        }
    }
}
impl Drop for Scratch {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}
fn null() -> std::fs::File {
    OpenOptions::new().read(true).write(true).open("NUL").unwrap()
}
fn wait_marker(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(path.exists(), "fixture did not reach its write");
}

#[test]
fn whitelisted_pipes_exchange_fixed_fixture_bytes_and_exclude_other_handle() {
    let s = Scratch::new();
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        bInheritHandle: BOOL(1),
        ..Default::default()
    };
    let event = unsafe { CreateEventW(Some(&attrs), true, false, PCWSTR::null()).unwrap() };
    // SAFETY: CreateEventW returned a new owned handle.
    let event = unsafe { OwnedHandle::from_raw_handle(event.0) };
    let mut flags = 0;
    unsafe { GetHandleInformation(HANDLE(event.as_raw_handle()), &mut flags).unwrap() };
    assert_ne!(flags & HANDLE_FLAG_INHERIT.0, 0);
    let spec = s.launch("pipe-probe", (event.as_raw_handle() as usize).to_string());
    let (input, mut input_writer) = io::pipe().unwrap();
    let (mut output, output_writer) = io::pipe().unwrap();
    let sink = null();
    let mut original_flags = 0;
    unsafe { GetHandleInformation(HANDLE(output_writer.as_raw_handle()), &mut original_flags).unwrap() };
    assert_eq!(original_flags & HANDLE_FLAG_INHERIT.0, 0);
    let cancel = AtomicBool::new(false);
    let mut exchange = Exchange::new(&json!({"id":1,"method":"fixture"}),
        deadline_after(Duration::from_secs(5)).unwrap(), 128).unwrap();
    let request = exchange.pending_write(&cancel).unwrap().to_vec();
    // This is a tiny, fixed fixture request, written before launch, not a general
    // bounded/cancellable transport write.
    input_writer.write_all(&request).unwrap();
    drop(input_writer);
    exchange.wrote(request.len(), &cancel).unwrap();
    assert_eq!(run_fixture_stdio(&spec, Duration::from_secs(5), &cancel,
        Duration::from_secs(2), [input.as_handle(), output_writer.as_handle(), sink.as_handle()]).unwrap(),
        Outcome::Exited(0));
    let mut after_flags = 0;
    unsafe { GetHandleInformation(HANDLE(output_writer.as_raw_handle()), &mut after_flags).unwrap() };
    assert_eq!(after_flags, original_flags);
    // Closing our remaining writer makes a short/absent response return EOF rather
    // than hang the test, even if a buggy fixture exits successfully without writing.
    drop(output_writer);
    // Read only the known fixture response after job cleanup, not concurrently
    // with a running child. This is not a general RPC read.
    let expected = b"{\"id\":1,\"result\":42}\n";
    let mut result = vec![0; expected.len()];
    output.read_exact(&mut result).unwrap();
    assert_eq!(&result, expected);
    assert_eq!(exchange.receive(&result, &cancel).unwrap(), result.len());
    assert_eq!(exchange.result(&cancel).unwrap(), Some(&json!(42)));
    assert_eq!(unsafe { WaitForSingleObject(HANDLE(event.as_raw_handle()), 0) }, WAIT_TIMEOUT,
        "unlisted inheritable event reached the fixture");
    // Positive control: the very same event is signalled when explicitly
    // whitelisted as the fixture's stdout handle.
    let positive = s.launch("event-probe", "unused");
    assert_eq!(run_fixture_stdio(&positive, Duration::from_secs(5), &cancel,
        Duration::from_secs(2), [sink.as_handle(), event.as_handle(), sink.as_handle()]).unwrap(),
        Outcome::Exited(0));
    assert_eq!(unsafe { WaitForSingleObject(HANDLE(event.as_raw_handle()), 0) }, WAIT_OBJECT_0);
}

#[test]
fn successful_silent_child_yields_eof_after_our_writer_is_closed() {
    let s = Scratch::new();
    let spec = s.launch("pipe-silent", "unused");
    let (mut output, writer) = io::pipe().unwrap();
    let sink = null();
    assert_eq!(run_fixture_stdio(&spec, Duration::from_secs(5), &AtomicBool::new(false),
        Duration::from_secs(2), [sink.as_handle(), writer.as_handle(), sink.as_handle()]).unwrap(),
        Outcome::Exited(0));
    drop(writer);
    assert_eq!(output.read_exact(&mut [0u8; 1]).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
}

#[test]
fn flooding_fixture_is_terminated_on_timeout_without_a_reader_worker() {
    let s = Scratch::new();
    let ready = s.0.join("ready");
    let spec = s.launch("pipe-flood", ready.as_os_str());
    let (output, writer) = io::pipe().unwrap();
    let sink = null();
    let start = Instant::now();
    assert_eq!(run_fixture_stdio(&spec, Duration::from_secs(1), &AtomicBool::new(false),
        Duration::from_secs(2), [sink.as_handle(), writer.as_handle(), sink.as_handle()]).unwrap(),
        Outcome::TimedOut);
    assert!(ready.exists());
    assert!(start.elapsed() < Duration::from_secs(5));
    drop(output);
}

#[test]
fn flooding_fixture_is_terminated_on_cancellation_without_a_reader_worker() {
    let s = Scratch::new();
    let ready = s.0.join("ready");
    let spec = s.launch("pipe-flood", ready.as_os_str());
    let (output, writer) = io::pipe().unwrap();
    let sink = null();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let marker = ready.clone();
    let notifier = thread::spawn(move || {
        wait_marker(&marker);
        thread::sleep(Duration::from_millis(100));
        flag.store(true, Ordering::Release);
    });
    let start = Instant::now();
    let outcome = run_fixture_stdio(&spec, Duration::from_secs(8), &cancel,
        Duration::from_secs(2), [sink.as_handle(), writer.as_handle(), sink.as_handle()]);
    notifier.join().unwrap();
    assert_eq!(outcome.unwrap(), Outcome::Cancelled);
    assert!(start.elapsed() < Duration::from_secs(5));
    drop(output);
}

#[test]
fn redirected_child_job_still_cleans_its_fixture_descendant() {
    let s = Scratch::new();
    let ready = s.0.join("descendant-ready");
    let late = s.0.join("descendant-survived");
    let mut spec = s.launch("tree", ready.as_os_str());
    spec.args.push(late.as_os_str().into());
    let (output, writer) = io::pipe().unwrap();
    let sink = null();
    assert_eq!(run_fixture_stdio(&spec, Duration::from_secs(1), &AtomicBool::new(false),
        Duration::from_secs(2), [sink.as_handle(), writer.as_handle(), sink.as_handle()]).unwrap(),
        Outcome::TimedOut);
    assert!(ready.exists());
    thread::sleep(Duration::from_millis(1200));
    assert!(!late.exists());
    drop(output);
}

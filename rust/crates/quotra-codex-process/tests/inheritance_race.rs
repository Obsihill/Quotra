#![cfg(all(windows, feature = "fixture"))]
//! Controlled reproduction of the Win32 inheritance window, not a launcher fix.
use quotra_codex_process::{
    overlapped_fixture::{Direction, Outcome, Pair},
    process::{run_fixture_stdio_owned_with_hook_until, Launch, Outcome as ProcessOutcome},
};
use std::{
    fs, io,
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{BOOL, PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            DuplicateHandle, GetHandleInformation, DUPLICATE_SAME_ACCESS, HANDLE,
            HANDLE_FLAG_INHERIT, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        System::{JobObjects::*, Threading::*},
    },
};

static NEXT: AtomicU64 = AtomicU64::new(0);
// The unrestricted observer must not inherit writers from the other test.
static INHERITANCE_TEST_LOCK: Mutex<()> = Mutex::new(());
const CLEANUP: Duration = Duration::from_secs(3);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("quotra-inheritance-probe");
        fs::create_dir_all(&root).unwrap();
        loop {
            let path = root.join(format!(
                "{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create fixture directory: {e}"),
            }
        }
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.0) }
    }
}

// The only child is synthetic, created suspended and assigned to a kill-on-close
// job at creation. An unwind drops the job; no PID lookup or fallback is used.
struct Child {
    process: OwnedHandle,
    _job: OwnedHandle,
}
impl Child {
    fn spawn(scratch: &Path, writer: usize) -> Self {
        unsafe {
            let job = CreateJobObjectW(None, PCWSTR::null()).unwrap();
            let job = OwnedHandle::from_raw_handle(job.0);
            let job_raw = HANDLE(job.as_raw_handle());
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job_raw,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&limits) as u32,
            )
            .unwrap();
            let mut size = 0;
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
            assert!(size > 0);
            let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
            let ptr = LPPROC_THREAD_ATTRIBUTE_LIST(buffer.as_mut_ptr().cast());
            InitializeProcThreadAttributeList(Some(ptr), 1, None, &mut size).unwrap();
            let attrs = Attributes(ptr);
            UpdateProcThreadAttribute(
                attrs.0,
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                Some((&job_raw as *const HANDLE).cast()),
                size_of::<HANDLE>(),
                None,
                None,
            )
            .unwrap();
            // Deliberately NO handle-list attribute: model an unrelated unrestricted
            // bInheritHandles=TRUE spawn during the parent's duplicate window.
            let mut startup = STARTUPINFOEXW::default();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup.lpAttributeList = attrs.0;
            let exe = Path::new(env!("CARGO_BIN_EXE_synthetic-codex-process"));
            let executable: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
            let cwd: Vec<u16> = scratch.as_os_str().encode_wide().chain(Some(0)).collect();
            let mut command: Vec<u16> =
                format!("\"{}\" leaked-writer-probe {writer}", exe.display())
                    .encode_utf16()
                    .chain(Some(0))
                    .collect();
            let environment = [0u16; 2];
            let mut info = PROCESS_INFORMATION::default();
            CreateProcessW(
                PCWSTR(executable.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                true,
                EXTENDED_STARTUPINFO_PRESENT
                    | CREATE_SUSPENDED
                    | CREATE_NO_WINDOW
                    | CREATE_UNICODE_ENVIRONMENT,
                Some(environment.as_ptr().cast()),
                PCWSTR(cwd.as_ptr()),
                &startup.StartupInfo,
                &mut info,
            )
            .unwrap();
            let process = OwnedHandle::from_raw_handle(info.hProcess.0);
            let thread = OwnedHandle::from_raw_handle(info.hThread.0);
            // Own the exact process before any fallible verification. Drop also
            // terminates it if job membership cannot be verified.
            let child = Self { process, _job: job };
            let mut member = BOOL(0);
            IsProcessInJob(
                HANDLE(child.process.as_raw_handle()),
                Some(job_raw),
                &mut member,
            )
            .unwrap();
            assert!(member.as_bool());
            assert_ne!(ResumeThread(HANDLE(thread.as_raw_handle())), u32::MAX);
            child
        }
    }
    fn wait(&self, millis: u32) -> windows::Win32::Foundation::WAIT_EVENT {
        unsafe { WaitForSingleObject(HANDLE(self.process.as_raw_handle()), millis) }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        let process = HANDLE(self.process.as_raw_handle());
        unsafe {
            if WaitForSingleObject(process, 0) != WAIT_OBJECT_0 {
                let _ = TerminateProcess(process, 1);
                let _ = WaitForSingleObject(process, 3000);
            }
        }
        // The job's kill-on-close remains the second cleanup mechanism.
    }
}

fn wait_marker(path: &Path) {
    let until = Instant::now() + Duration::from_secs(5);
    while !path.exists() && Instant::now() < until {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(path.exists(), "missing fixture marker: {path:?}");
}
struct CancelOnDrop<'a>(&'a AtomicBool);
impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[test]
fn unrestricted_spawn_inherits_transient_pipe_writer_and_delays_broken_pipe() {
    let _lock = INHERITANCE_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let scratch = Scratch::new();
    let mut pair = Pair::new(Direction::Read).unwrap();
    let mut source_flags = 0;
    unsafe {
        GetHandleInformation(HANDLE(pair.client.as_raw_handle()), &mut source_flags).unwrap()
    };
    assert_eq!(source_flags & HANDLE_FLAG_INHERIT.0, 0);
    // Equivalent to the launcher's inheritable DuplicateHandle, deliberately
    // held while the unrelated CreateProcessW executes. This reproduces the
    // dangerous ordering; it does not instrument or test run_inner itself.
    let duplicate = unsafe {
        let mut raw = HANDLE::default();
        DuplicateHandle(
            GetCurrentProcess(),
            HANDLE(pair.client.as_raw_handle()),
            GetCurrentProcess(),
            &mut raw,
            0,
            true,
            DUPLICATE_SAME_ACCESS,
        )
        .unwrap();
        OwnedHandle::from_raw_handle(raw.0)
    };
    let mut flags = 0;
    unsafe { GetHandleInformation(HANDLE(duplicate.as_raw_handle()), &mut flags).unwrap() };
    assert_ne!(flags & HANDLE_FLAG_INHERIT.0, 0);
    let child = Child::spawn(&scratch.0, duplicate.as_raw_handle() as usize);
    drop(duplicate);
    drop(pair.client);
    wait_marker(&scratch.0.join("ready"));
    // The child explicitly used the same inherited writer; no parent copy stays open.
    let report = pair
        .server
        .perform_next(
            vec![0; 1],
            Instant::now() + Duration::from_secs(3),
            &AtomicBool::new(false),
            CLEANUP,
        )
        .unwrap();
    assert_eq!(report.outcome, Outcome::Completed(vec![b'x']));
    let pending = AtomicBool::new(false);
    let cancel = AtomicBool::new(false);
    let result = thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let server = &mut pair.server;
        let pending_ref = &pending;
        let cancel_ref = &cancel;
        scope.spawn(move || {
            let result = server.perform_next_with_pending_signal(
                vec![0; 1],
                Instant::now() + Duration::from_secs(10),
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
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert_eq!(child.wait(0), WAIT_TIMEOUT);
        fs::write(scratch.0.join("close"), "close writer").unwrap();
        rx.recv_timeout(CLEANUP + Duration::from_secs(3)).unwrap()
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    wait_marker(&scratch.0.join("closed"));
    assert_eq!(
        child.wait(0),
        WAIT_TIMEOUT,
        "child must still be alive after closing the writer"
    );
    fs::write(scratch.0.join("exit"), "exit").unwrap();
    assert_eq!(child.wait(5000), WAIT_OBJECT_0);
    let mut code = u32::MAX;
    unsafe { GetExitCodeProcess(HANDLE(child.process.as_raw_handle()), &mut code).unwrap() };
    assert_eq!(code, 0);
}

// Unlike the independent reproduction above, this pauses inside the actual
// owned fixture launcher at its inheritable-duplicate window. The hook exists
// only with the fixture feature and is never used by the no-stdio launcher.
#[test]
fn actual_owned_launcher_leaks_writer_to_unrestricted_child_even_on_hook_error() {
    let _lock = INHERITANCE_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for fail_after_observer in [false, true] {
        let scratch = Scratch::new();
        let mut input = Pair::new(Direction::Write).unwrap();
        let mut output = Pair::new(Direction::Read).unwrap();
        let sink = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("NUL")
            .unwrap();
        for handle in [
            input.client.as_raw_handle(),
            output.client.as_raw_handle(),
            sink.as_raw_handle(),
        ] {
            let mut flags = 0;
            unsafe { GetHandleInformation(HANDLE(handle), &mut flags).unwrap() };
            assert_eq!(flags & HANDLE_FLAG_INHERIT.0, 0);
        }
        let spec = Launch {
            executable: PathBuf::from(env!("CARGO_BIN_EXE_synthetic-codex-process")),
            args: vec![
                "ov-close-stdout-handshake".into(),
                scratch.0.join("target-closed").into_os_string(),
                scratch.0.join("target-alive").into_os_string(),
            ],
            working_directory: scratch.0.clone(),
            environment: vec![],
        };
        let stop = AtomicBool::new(false);
        let cancel_read = AtomicBool::new(false);
        thread::scope(|scope| {
            let (observer_tx, observer_rx) = mpsc::channel();
            let (launcher_tx, launcher_rx) = mpsc::channel();
            let dir = &scratch.0;
            let stop_ref = &stop;
            scope.spawn(move || {
                let mut hook = |writer: BorrowedHandle<'_>| {
                    let child = Child::spawn(dir, writer.as_raw_handle() as usize);
                    observer_tx.send(child).unwrap();
                    if fail_after_observer {
                        Err(io::Error::other("injected before creation"))
                    } else {
                        Ok(())
                    }
                };
                let result = run_fixture_stdio_owned_with_hook_until(
                    &spec,
                    Instant::now() + Duration::from_secs(20),
                    stop_ref,
                    CLEANUP,
                    [input.client, output.client, sink.into()],
                    &mut hook,
                );
                let _ = launcher_tx.send(result);
            });
            // On any assertion failure request both workers to stop before scope joins.
            let _stop = CancelOnDrop(&stop);
            let observer = observer_rx
                .recv_timeout(CLEANUP + Duration::from_secs(3))
                .unwrap();
            wait_marker(&scratch.0.join("ready"));
            if fail_after_observer {
                let error = launcher_rx
                    .recv_timeout(CLEANUP + Duration::from_secs(3))
                    .unwrap()
                    .unwrap_err();
                assert!(error.to_string().contains("injected before creation"));
                assert!(!scratch.0.join("target-closed").exists());
            } else {
                wait_marker(&scratch.0.join("target-closed"));
                assert!(matches!(
                    launcher_rx.try_recv(),
                    Err(mpsc::TryRecvError::Empty)
                ));
            }
            assert_eq!(
                output
                    .server
                    .perform_next(
                        vec![0; 1],
                        Instant::now() + CLEANUP,
                        &AtomicBool::new(false),
                        CLEANUP
                    )
                    .unwrap()
                    .outcome,
                Outcome::Completed(vec![b'x'])
            );
            let pending = AtomicBool::new(false);
            thread::scope(|read_scope| {
                let (tx, rx) = mpsc::channel();
                let output = &mut output.server;
                let pending_ref = &pending;
                let cancel_ref = &cancel_read;
                read_scope.spawn(move || {
                    let result = output.perform_next_with_pending_signal(
                        vec![0; 1],
                        Instant::now() + Duration::from_secs(12),
                        cancel_ref,
                        CLEANUP,
                        pending_ref,
                    );
                    let _ = tx.send(result);
                });
                let _cancel = CancelOnDrop(&cancel_read);
                let until = Instant::now() + Duration::from_secs(5);
                while !pending.load(Ordering::Acquire) && Instant::now() < until {
                    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
                    thread::sleep(Duration::from_millis(2));
                }
                assert!(pending.load(Ordering::Acquire));
                assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
                assert_eq!(observer.wait(0), WAIT_TIMEOUT);
                fs::write(scratch.0.join("close"), "close writer").unwrap();
                assert_eq!(
                    rx.recv_timeout(CLEANUP + Duration::from_secs(3))
                        .unwrap()
                        .unwrap_err()
                        .kind(),
                    io::ErrorKind::BrokenPipe
                );
            });
            wait_marker(&scratch.0.join("closed"));
            assert_eq!(observer.wait(0), WAIT_TIMEOUT);
            if !fail_after_observer {
                assert!(matches!(
                    launcher_rx.try_recv(),
                    Err(mpsc::TryRecvError::Empty)
                ));
                assert_eq!(
                    input
                        .server
                        .perform_next(
                            vec![b'x'],
                            Instant::now() + CLEANUP,
                            &AtomicBool::new(false),
                            CLEANUP
                        )
                        .unwrap()
                        .outcome,
                    Outcome::Completed(vec![b'x'])
                );
                wait_marker(&scratch.0.join("target-alive"));
                stop.store(true, Ordering::Release);
                assert_eq!(
                    launcher_rx
                        .recv_timeout(CLEANUP + Duration::from_secs(3))
                        .unwrap()
                        .unwrap(),
                    ProcessOutcome::Cancelled
                );
            }
            fs::write(scratch.0.join("exit"), "exit").unwrap();
            assert_eq!(observer.wait(5000), WAIT_OBJECT_0);
            let mut code = u32::MAX;
            unsafe {
                GetExitCodeProcess(HANDLE(observer.process.as_raw_handle()), &mut code).unwrap()
            };
            assert_eq!(code, 0);
            let until = Instant::now() + CLEANUP;
            loop {
                let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
                unsafe {
                    QueryInformationJobObject(
                        Some(HANDLE(observer._job.as_raw_handle())),
                        JobObjectBasicAccountingInformation,
                        (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                        size_of_val(&info) as u32,
                        None,
                    )
                    .unwrap();
                }
                if info.ActiveProcesses == 0 {
                    break;
                }
                assert!(Instant::now() < until, "observer job did not become empty");
                thread::sleep(Duration::from_millis(2));
            }
            // The unrestricted observer inherited all three duplicates; its
            // stdin reader also stays open until that process exits.
            assert!(input
                .server
                .perform_next(
                    vec![b'x'],
                    Instant::now() + CLEANUP,
                    &AtomicBool::new(false),
                    CLEANUP,
                )
                .is_err());
        });
    }
}

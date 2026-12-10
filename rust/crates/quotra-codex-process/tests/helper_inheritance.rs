#![cfg(all(windows, feature = "fixture"))]
//! Synthetic helper-table experiment only; this does not call the launcher.
use quotra_codex_process::overlapped_fixture::{Direction, Outcome, Pair, Server};
use std::{
    fs, io,
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{BOOL, PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            DuplicateHandle, GetHandleInformation, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS,
            HANDLE, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        System::{JobObjects::*, Threading::*},
    },
};

const TIMEOUT: Duration = Duration::from_secs(5);
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("quotra-helper-probe");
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
                Err(e) => panic!("scratch: {e}"),
            }
        }
    }
    fn wait(&self, name: &str) {
        let path = self.0.join(name);
        let end = Instant::now() + TIMEOUT;
        while !path.exists() && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(path.exists(), "missing marker {name}");
    }
    fn publish(&self, name: &str, contents: &str) {
        let pending = self.0.join(format!("{name}.part"));
        fs::write(&pending, contents).unwrap();
        fs::rename(pending, self.0.join(name)).unwrap();
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}
fn flags(h: HANDLE) -> u32 {
    let mut value = 0;
    unsafe { GetHandleInformation(h, &mut value).unwrap() };
    value
}
fn job() -> OwnedHandle {
    unsafe {
        let h = OwnedHandle::from_raw_handle(CreateJobObjectW(None, PCWSTR::null()).unwrap().0);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            raw(&h),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of_val(&limits) as u32,
        )
        .unwrap();
        h
    }
}
struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe {
            DeleteProcThreadAttributeList(self.0);
        }
    }
}

// Exact process handles, never PIDs; kill-on-close jobs remain a second fallback.
struct Child {
    process: OwnedHandle,
    thread: OwnedHandle,
}
impl Child {
    fn wait(&self, ms: u32) -> windows::Win32::Foundation::WAIT_EVENT {
        unsafe { WaitForSingleObject(raw(&self.process), ms) }
    }
    fn resume(&self) {
        assert_ne!(unsafe { ResumeThread(raw(&self.thread)) }, u32::MAX);
    }
    fn member(&self, job: &OwnedHandle) {
        let mut yes = BOOL(0);
        unsafe {
            IsProcessInJob(raw(&self.process), Some(raw(job)), &mut yes).unwrap();
        }
        assert!(yes.as_bool());
    }
    fn exited_ok(&self) {
        assert_eq!(self.wait(5000), WAIT_OBJECT_0);
        let mut code = u32::MAX;
        unsafe {
            GetExitCodeProcess(raw(&self.process), &mut code).unwrap();
        }
        assert_eq!(code, 0);
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        unsafe {
            if self.wait(0) != WAIT_OBJECT_0 {
                let _ = TerminateProcess(raw(&self.process), 1);
                let _ = self.wait(3000);
            }
        }
    }
}

enum SpawnMode {
    Normal,
    Unrestricted,
    MissingExe,
}
// Inputs live until attributes are deleted, including on CreateProcess failure.
fn spawn(
    scratch: &Path,
    mode: &str,
    arg: Option<usize>,
    assigned_job: &OwnedHandle,
    parent: Option<&Child>,
    inherited: &[HANDLE],
    kind: SpawnMode,
) -> windows::core::Result<Child> {
    unsafe {
        let job_value = raw(assigned_job);
        let parent_value = parent.map(|p| raw(&p.process));
        let count = 1 + u32::from(parent.is_some()) + u32::from(!inherited.is_empty());
        let mut bytes = 0;
        let _ = InitializeProcThreadAttributeList(None, count, None, &mut bytes);
        assert!(bytes > 0);
        let mut buffer = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let ptr = LPPROC_THREAD_ATTRIBUTE_LIST(buffer.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(ptr), count, None, &mut bytes)?;
        let attrs = Attributes(ptr);
        UpdateProcThreadAttribute(
            attrs.0,
            0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
            Some((&job_value as *const HANDLE).cast()),
            size_of::<HANDLE>(),
            None,
            None,
        )?;
        if let Some(ref p) = parent_value {
            UpdateProcThreadAttribute(
                attrs.0,
                0,
                PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
                Some((p as *const HANDLE).cast()),
                size_of::<HANDLE>(),
                None,
                None,
            )?;
        }
        // In this variation the three stdio values are deliberately NOT in
        // the handle list. The fourth value is an unrelated listed event.
        let whitelist = if mode == "helper-stdio-only" {
            assert_eq!(inherited.len(), 4);
            &inherited[3..]
        } else {
            inherited
        };
        if !whitelist.is_empty() {
            UpdateProcThreadAttribute(
                attrs.0,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(whitelist.as_ptr().cast()),
                size_of_val(whitelist),
                None,
                None,
            )?;
        }
        let exe = if matches!(kind, SpawnMode::MissingExe) {
            scratch.join("does-not-exist.exe")
        } else {
            PathBuf::from(env!("CARGO_BIN_EXE_synthetic-codex-process"))
        };
        let exe_w: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
        let cwd_w: Vec<u16> = scratch.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut command: Vec<u16> = format!(
            "\"{}\" {} {}",
            exe.display(),
            mode,
            arg.map(|v| v.to_string()).unwrap_or_default()
        )
        .encode_utf16()
        .chain(Some(0))
        .collect();
        let environment = [0u16; 2];
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = attrs.0;
        if !inherited.is_empty() && mode != "helper-diagnostic-handle-only" {
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            if mode == "helper-three-pipe" || mode == "helper-stdio-only" {
                assert_eq!(
                    inherited.len(),
                    if mode == "helper-stdio-only" { 4 } else { 3 }
                );
                startup.StartupInfo.hStdInput = inherited[0];
                startup.StartupInfo.hStdOutput = inherited[1];
                startup.StartupInfo.hStdError = inherited[2];
            } else {
                startup.StartupInfo.hStdInput = inherited[inherited.len() - 1];
                startup.StartupInfo.hStdOutput = inherited[0];
                startup.StartupInfo.hStdError = inherited[inherited.len() - 1];
            }
        }
        let mut pi = PROCESS_INFORMATION::default();
        CreateProcessW(
            PCWSTR(exe_w.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            matches!(kind, SpawnMode::Unrestricted) || !inherited.is_empty(),
            EXTENDED_STARTUPINFO_PRESENT
                | CREATE_SUSPENDED
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT,
            Some(environment.as_ptr().cast()),
            PCWSTR(cwd_w.as_ptr()),
            &startup.StartupInfo,
            &mut pi,
        )?;
        Ok(Child {
            process: OwnedHandle::from_raw_handle(pi.hProcess.0),
            thread: OwnedHandle::from_raw_handle(pi.hThread.0),
        })
    }
}

// Each owned remote value is removed exactly once. DUPLICATE_CLOSE_SOURCE closes
// even on failure: never retry an uncertain value. The helper job is the fallback.
struct Remote<'a> {
    helper: &'a Child,
    value: Option<HANDLE>,
}
impl<'a> Remote<'a> {
    fn new(helper: &'a Child, source: HANDLE) -> Self {
        assert_eq!(flags(source) & HANDLE_FLAG_INHERIT.0, 0);
        assert_eq!(helper.wait(0), WAIT_TIMEOUT);
        let mut value = HANDLE::default();
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                source,
                raw(&helper.process),
                &mut value,
                0,
                true,
                DUPLICATE_SAME_ACCESS,
            )
            .unwrap();
        }
        let copy = Self {
            helper,
            value: Some(value),
        };
        assert_eq!(flags(source) & HANDLE_FLAG_INHERIT.0, 0);
        copy
    }
    fn value(&self) -> HANDLE {
        self.value.unwrap()
    }
    fn close(&mut self) -> windows::core::Result<()> {
        let value = self.value.take().unwrap();
        let mut copy = HANDLE::default();
        let result = unsafe {
            DuplicateHandle(
                raw(&self.helper.process),
                value,
                GetCurrentProcess(),
                &mut copy,
                0,
                false,
                DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE,
            )
        };
        if result.is_ok() {
            drop(unsafe { OwnedHandle::from_raw_handle(copy.0) });
        }
        result
    }
}
impl Drop for Remote<'_> {
    fn drop(&mut self) {
        if self.value.is_some() {
            let _ = self.close();
        }
    }
}
fn remote_exists(helper: &Child, value: HANDLE) -> bool {
    let mut local = HANDLE::default();
    let result = unsafe {
        DuplicateHandle(
            raw(&helper.process),
            value,
            GetCurrentProcess(),
            &mut local,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if result.is_ok() {
        drop(unsafe { OwnedHandle::from_raw_handle(local.0) });
    }
    result.is_ok()
}
fn handle_count(child: &Child) -> u32 {
    let mut count = 0;
    unsafe {
        GetProcessHandleCount(raw(&child.process), &mut count).unwrap();
    }
    count
}
fn active(job: &OwnedHandle) -> u32 {
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    unsafe {
        QueryInformationJobObject(
            Some(raw(job)),
            JobObjectBasicAccountingInformation,
            (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
            size_of_val(&info) as u32,
            None,
        )
        .unwrap();
    }
    info.ActiveProcesses
}
fn wait_empty(job: &OwnedHandle) {
    let end = Instant::now() + TIMEOUT;
    while active(job) != 0 && Instant::now() < end {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(active(job), 0, "job still has active processes");
}
fn helper(scratch: &Scratch, outer: &OwnedHandle) -> Child {
    let h = spawn(
        &scratch.0,
        "helper-idle",
        None,
        outer,
        None,
        &[],
        SpawnMode::Normal,
    )
    .unwrap();
    h.member(outer);
    h.resume();
    scratch.wait("helper-ready");
    assert_eq!(h.wait(0), WAIT_TIMEOUT);
    h
}
fn wait_child_marker(scratch: &Scratch, child: &Child, name: &str) {
    let path = scratch.0.join(name);
    let end = Instant::now() + TIMEOUT;
    while !path.exists() && Instant::now() < end {
        if child.wait(0) == WAIT_OBJECT_0 {
            let mut code = u32::MAX;
            unsafe { GetExitCodeProcess(raw(&child.process), &mut code).unwrap() };
            panic!("child exited with code {code} before marker {name}");
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(path.exists(), "missing marker {name}; child still running");
}
fn read(server: &mut Server) -> io::Result<Outcome> {
    server
        .perform_next(
            vec![0; 1],
            Instant::now() + TIMEOUT,
            &AtomicBool::new(false),
            Duration::from_secs(3),
        )
        .map(|r| r.outcome)
}

struct CancelOnDrop<'a>(&'a AtomicBool);
impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn injected_partial(helper: &Child, source: HANDLE, observed: &mut HANDLE) -> io::Result<()> {
    let copy = Remote::new(helper, source);
    *observed = copy.value();
    assert!(remote_exists(helper, *observed));
    Err(io::Error::other("injected failure after first duplication"))
}

// NtQueryInformationProcess ProcessBasicInformation; verify actual nominal parent,
// independently of the handle list. This is a test-only native API observation.
#[repr(C)]
struct Basic {
    exit_status: isize,
    peb: usize,
    affinity: usize,
    priority: isize,
    pid: usize,
    parent_pid: usize,
}
#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationProcess(
        process: HANDLE,
        class: u32,
        info: *mut Basic,
        length: u32,
        returned: *mut u32,
    ) -> i32;
    fn NtCompareObjects(first: HANDLE, second: HANDLE) -> i32;
}

// ProcessHandleInformation (51) on only this test process and its synthetic
// child. Type-filter entries against the known writer before duplication; some
// unrelated object types cannot be duplicated. Values remain transient.
#[repr(C)]
struct HandleEntry {
    value: HANDLE,
    handle_count: usize,
    pointer_count: usize,
    access: u32,
    object_type: u32,
    attributes: u32,
    reserved: u32,
}
fn handle_snapshot(process: HANDLE) -> Vec<(usize, u32)> {
    let mut buffer = vec![0usize; 65536 / size_of::<usize>()];
    let status = unsafe {
        NtQueryInformationProcess(
            process,
            51,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * size_of::<usize>()) as u32,
            std::ptr::null_mut(),
        )
    };
    assert_eq!(status, 0, "bounded handle snapshot failed: {status:#x}");
    let count = buffer[0];
    let header = 2 * size_of::<usize>();
    assert!(count <= (buffer.len() * size_of::<usize>() - header) / size_of::<HandleEntry>());
    let entries =
        unsafe { std::slice::from_raw_parts(buffer.as_ptr().add(2).cast::<HandleEntry>(), count) };
    entries
        .iter()
        .map(|entry| (entry.value.0 as usize, entry.object_type))
        .collect()
}
fn matching_writers(child: &Child, writer: HANDLE) -> Vec<usize> {
    let current = unsafe { GetCurrentProcess() };
    let own = handle_snapshot(current);
    let writer_type = own
        .iter()
        .find(|(value, _)| *value == writer.0 as usize)
        .expect("known writer absent from own snapshot")
        .1;
    let entries = handle_snapshot(raw(&child.process));
    let mut matching = Vec::new();
    for (value, object_type) in entries {
        if object_type != writer_type {
            continue;
        }
        let mut local = HANDLE::default();
        unsafe {
            DuplicateHandle(
                raw(&child.process),
                HANDLE(value as *mut _),
                current,
                &mut local,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
        }
        .expect("file snapshot entry could not be duplicated; snapshot is inconclusive");
        let copy = unsafe { OwnedHandle::from_raw_handle(local.0) };
        let comparison = unsafe { NtCompareObjects(raw(&copy), writer) };
        assert!(
            comparison == 0 || comparison as u32 == 0xc000_01ac,
            "object comparison failed: {comparison:#x}"
        );
        if comparison == 0 {
            matching.push(value);
        }
    }
    matching.sort_unstable();
    matching
}
fn parent_pid(child: &Child) -> usize {
    let mut basic = Basic {
        exit_status: 0,
        peb: 0,
        affinity: 0,
        priority: 0,
        pid: 0,
        parent_pid: 0,
    };
    let status = unsafe {
        NtQueryInformationProcess(
            raw(&child.process),
            0,
            &mut basic,
            size_of::<Basic>() as u32,
            std::ptr::null_mut(),
        )
    };
    assert_eq!(status, 0);
    basic.parent_pid
}

#[test]
fn diagnose_target_writer_copies() {
    for mode in [
        "helper-diagnostic",
        "helper-diagnostic-clear",
        "helper-diagnostic-extra",
        "helper-diagnostic-handle-only",
        "helper-diagnostic-slots",
    ] {
        let scratch = Scratch::new();
        let outer = job();
        let inner = job();
        let helper = helper(&scratch, &outer);
        let baseline = handle_count(&helper);
        let mut pair = Pair::new(Direction::Read).unwrap();
        let dummy = unsafe {
            OwnedHandle::from_raw_handle(CreateEventW(None, true, false, PCWSTR::null()).unwrap().0)
        };
        let mut writer = Remote::new(&helper, HANDLE(pair.client.as_raw_handle()));
        let mut other = Remote::new(&helper, raw(&dummy));
        assert_eq!(
            unsafe {
                NtCompareObjects(
                    HANDLE(pair.client.as_raw_handle()),
                    HANDLE(pair.client.as_raw_handle()),
                )
            },
            0
        );
        assert_eq!(
            unsafe { NtCompareObjects(HANDLE(pair.client.as_raw_handle()), raw(&dummy)) } as u32,
            0xc000_01ac
        );
        let writer_value = writer.value().0 as usize;
        let other_value = other.value();
        let inherited =
            if mode == "helper-diagnostic-slots" || mode == "helper-diagnostic-handle-only" {
                vec![writer.value()]
            } else {
                vec![writer.value(), other.value()]
            };
        let child = spawn(
            &scratch.0,
            mode,
            Some(writer_value),
            &inner,
            Some(&helper),
            &inherited,
            SpawnMode::Normal,
        )
        .unwrap();
        child.member(&inner);
        child.member(&outer);
        assert_eq!(
            parent_pid(&child),
            unsafe { GetProcessId(raw(&helper.process)) } as usize
        );
        let pre = matching_writers(&child, HANDLE(pair.client.as_raw_handle()));
        writer.close().unwrap();
        other.close().unwrap();
        assert!(!remote_exists(&helper, HANDLE(writer_value as *mut _)));
        assert!(!remote_exists(&helper, other_value));
        assert_eq!(handle_count(&helper), baseline);
        child.resume();
        wait_child_marker(&scratch, &child, "diagnostic-ready");
        let stdout: usize = fs::read_to_string(scratch.0.join("diagnostic-ready"))
            .unwrap()
            .parse()
            .unwrap();
        let ready = matching_writers(&child, HANDLE(pair.client.as_raw_handle()));
        assert!(
            ready.contains(&stdout),
            "{mode}: stdout missing from snapshot {ready:?}"
        );
        assert_eq!(
            read(&mut pair.server).unwrap(),
            Outcome::Completed(vec![b'x'])
        );
        fs::write(scratch.0.join("close-target"), "close").unwrap();
        wait_child_marker(&scratch, &child, "diagnostic-closed");
        let closed = matching_writers(&child, HANDLE(pair.client.as_raw_handle()));
        let slots: Vec<usize> = if mode == "helper-diagnostic-handle-only" {
            vec![]
        } else {
            fs::read_to_string(scratch.0.join("stdio-values"))
                .unwrap()
                .split_whitespace()
                .map(|v| v.parse().unwrap())
                .collect()
        };
        println!("{mode}: inherited={writer_value}, suspended={pre:?}, stdio={slots:?}, writer={stdout}, ready={ready:?}, after_close={closed:?}");
        let mut expected_pre = vec![writer_value];
        if mode == "helper-diagnostic-slots" {
            assert_eq!(slots.len(), 3);
            expected_pre.extend_from_slice(&slots);
        } else if mode != "helper-diagnostic-handle-only" {
            assert_eq!(slots.len(), 3);
            assert_eq!(slots[1], stdout);
            expected_pre.push(stdout);
        } else {
            assert_eq!(stdout, writer_value);
        }
        expected_pre.sort_unstable();
        expected_pre.dedup();
        assert_eq!(pre, expected_pre);
        if mode != "helper-diagnostic-handle-only" {
            assert_ne!(stdout, writer_value);
        }
        if mode == "helper-diagnostic-slots" {
            assert_eq!(
                pre.len(),
                4,
                "each stdio slot and listed writer has its own handle"
            );
        }
        let mut expected_ready = pre.clone();
        if mode == "helper-diagnostic-extra" {
            let extra: usize = fs::read_to_string(scratch.0.join("extra-value"))
                .unwrap()
                .parse()
                .unwrap();
            expected_ready.push(extra);
        }
        expected_ready.sort_unstable();
        assert_eq!(ready, expected_ready);
        expected_ready.retain(|&value| value != stdout);
        assert_eq!(closed, expected_ready);
        drop(pair.client);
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
                    Duration::from_secs(3),
                    pending_ref,
                );
                let _ = tx.send(result);
            });
            let _guard = CancelOnDrop(&cancel);
            let before = if closed.is_empty() {
                Some(rx.recv_timeout(TIMEOUT).unwrap())
            } else {
                let until = Instant::now() + TIMEOUT;
                while !pending.load(Ordering::Acquire) && Instant::now() < until {
                    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
                    thread::sleep(Duration::from_millis(2));
                }
                assert!(pending.load(Ordering::Acquire));
                assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
                assert_eq!(child.wait(0), WAIT_TIMEOUT);
                None
            };
            println!(
                "{mode}: pending before final close={}, result={before:?}",
                pending.load(Ordering::Acquire)
            );
            scratch.publish(
                "close-extra",
                &closed
                    .iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            wait_child_marker(&scratch, &child, "extra-closed");
            let result = match before {
                Some(result) => result,
                None => rx.recv_timeout(Duration::from_secs(4)).unwrap(),
            };
            assert_eq!(child.wait(0), WAIT_TIMEOUT);
            result
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        fs::write(scratch.0.join("confirm-target"), "confirm").unwrap();
        wait_child_marker(&scratch, &child, "target-confirmed");
        assert_eq!(child.wait(0), WAIT_TIMEOUT);
        fs::write(scratch.0.join("exit-target"), "exit").unwrap();
        child.exited_ok();
        wait_empty(&inner);
        unsafe { TerminateProcess(raw(&helper.process), 0).unwrap() };
        assert_eq!(helper.wait(5000), WAIT_OBJECT_0);
        wait_empty(&outer);
    }
}

#[test]
fn helper_table_whitelist_and_cleanup_success() {
    let scratch = Scratch::new();
    let outer = job();
    let inner = job();
    let helper = helper(&scratch, &outer);
    let baseline = handle_count(&helper);
    let mut pair = Pair::new(Direction::Read).unwrap();
    let event = unsafe {
        OwnedHandle::from_raw_handle(CreateEventW(None, true, false, PCWSTR::null()).unwrap().0)
    };
    let dummy = unsafe {
        OwnedHandle::from_raw_handle(CreateEventW(None, true, false, PCWSTR::null()).unwrap().0)
    };
    let mut writer = Remote::new(&helper, HANDLE(pair.client.as_raw_handle()));
    let mut other_stdio = Remote::new(&helper, raw(&dummy));
    let mut excluded = Remote::new(&helper, raw(&event));
    let writer_value = writer.value();
    let dummy_value = other_stdio.value();
    let excluded_value = excluded.value();
    assert!(
        remote_exists(&helper, writer_value)
            && remote_exists(&helper, dummy_value)
            && remote_exists(&helper, excluded_value)
    );
    assert_eq!(handle_count(&helper), baseline + 3);
    // Force an unrestricted parent-table inheriting spawn while helper copies exist.
    let observer = spawn(
        &scratch.0,
        "helper-source-absent",
        Some(pair.client.as_raw_handle() as usize),
        &outer,
        None,
        &[],
        SpawnMode::Unrestricted,
    )
    .unwrap();
    observer.member(&outer);
    observer.resume();
    observer.exited_ok();
    scratch.wait("observer-done");
    // Positive control: this remote event really can be inherited and signalled
    // when it is listed; the target below must not receive it when unlisted.
    let control = spawn(
        &scratch.0,
        "event-probe",
        None,
        &inner,
        Some(&helper),
        &[excluded_value],
        SpawnMode::Normal,
    )
    .unwrap();
    control.member(&outer);
    control.member(&inner);
    control.resume();
    control.exited_ok();
    assert_eq!(
        unsafe { WaitForSingleObject(raw(&event), 0) },
        WAIT_OBJECT_0
    );
    unsafe {
        ResetEvent(raw(&event)).unwrap();
    }
    let target = spawn(
        &scratch.0,
        "helper-target",
        Some(excluded_value.0 as usize),
        &inner,
        Some(&helper),
        &[writer_value, dummy_value],
        SpawnMode::Normal,
    )
    .unwrap();
    target.member(&outer);
    target.member(&inner);
    assert_eq!(
        parent_pid(&target),
        unsafe { GetProcessId(raw(&helper.process)) } as usize
    );
    let suspended_writers = matching_writers(&target, HANDLE(pair.client.as_raw_handle()));
    writer.close().unwrap();
    other_stdio.close().unwrap();
    excluded.close().unwrap();
    assert!(
        !remote_exists(&helper, writer_value)
            && !remote_exists(&helper, dummy_value)
            && !remote_exists(&helper, excluded_value)
    );
    assert_eq!(handle_count(&helper), baseline);
    assert_eq!(
        flags(HANDLE(pair.client.as_raw_handle())) & HANDLE_FLAG_INHERIT.0,
        0
    );
    target.resume();
    wait_child_marker(&scratch, &target, "target-ready");
    let stdout: usize = fs::read_to_string(scratch.0.join("target-ready"))
        .unwrap()
        .parse()
        .unwrap();
    let mut expected = vec![stdout, writer_value.0 as usize];
    expected.sort_unstable();
    assert_ne!(expected[0], expected[1]);
    assert_eq!(suspended_writers, expected);
    assert_eq!(
        matching_writers(&target, HANDLE(pair.client.as_raw_handle())),
        expected
    );
    assert_eq!(
        read(&mut pair.server).unwrap(),
        Outcome::Completed(vec![b'x'])
    );
    assert_eq!(unsafe { WaitForSingleObject(raw(&event), 0) }, WAIT_TIMEOUT);
    fs::write(scratch.0.join("close-target"), "close").unwrap();
    wait_child_marker(&scratch, &target, "target-closed");
    assert_eq!(
        matching_writers(&target, HANDLE(pair.client.as_raw_handle())),
        vec![writer_value.0 as usize]
    );
    drop(pair.client);
    assert_eq!(target.wait(0), WAIT_TIMEOUT);
    assert_eq!(helper.wait(0), WAIT_TIMEOUT);
    // The listed writer still exists in the target after the separate stdout
    // startup handle is closed. Observe pending until the target exits.
    let cancel = AtomicBool::new(false);
    let pending = AtomicBool::new(false);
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
                Duration::from_secs(3),
                pending_ref,
            );
            let _ = tx.send(result);
        });
        let _guard = CancelOnDrop(&cancel);
        let until = Instant::now() + TIMEOUT;
        while !pending.load(Ordering::Acquire) && Instant::now() < until {
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
            thread::sleep(Duration::from_millis(2));
        }
        assert!(pending.load(Ordering::Acquire));
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert_eq!(target.wait(0), WAIT_TIMEOUT);
        fs::write(scratch.0.join("exit-target"), "exit").unwrap();
        target.exited_ok();
        rx.recv_timeout(Duration::from_secs(8)).unwrap()
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    wait_empty(&inner);
    // Explicit exact helper shutdown; Drop and job handle are unwind fallbacks.
    unsafe {
        TerminateProcess(raw(&helper.process), 0).unwrap();
    }
    assert_eq!(helper.wait(5000), WAIT_OBJECT_0);
    wait_empty(&outer);
}

#[test]
fn partial_and_create_failure_close_remote_handles() {
    let scratch = Scratch::new();
    let outer = job();
    let inner = job();
    let helper = helper(&scratch, &outer);
    let baseline = handle_count(&helper);
    let mut pair = Pair::new(Direction::Read).unwrap();
    // Returning the injected error drops the guard and closes the remote copy.
    let mut partial = HANDLE::default();
    assert!(injected_partial(&helper, HANDLE(pair.client.as_raw_handle()), &mut partial).is_err());
    assert!(!remote_exists(&helper, partial));
    assert_eq!(handle_count(&helper), baseline);
    let mut writer = Remote::new(&helper, HANDLE(pair.client.as_raw_handle()));
    let value = writer.value();
    assert!(spawn(
        &scratch.0,
        "helper-target",
        Some(0),
        &inner,
        Some(&helper),
        &[value],
        SpawnMode::MissingExe,
    )
    .is_err());
    writer.close().unwrap();
    assert!(!remote_exists(&helper, value));
    assert_eq!(handle_count(&helper), baseline);
    assert_eq!(
        flags(HANDLE(pair.client.as_raw_handle())) & HANDLE_FLAG_INHERIT.0,
        0
    );
    drop(pair.client);
    assert_eq!(
        read(&mut pair.server).unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert_eq!(helper.wait(0), WAIT_TIMEOUT);
    unsafe {
        TerminateProcess(raw(&helper.process), 0).unwrap();
    }
    assert_eq!(helper.wait(5000), WAIT_OBJECT_0);
    wait_empty(&inner);
    wait_empty(&outer);
}

#[test]
fn helper_real_three_pipe_handoff_and_live_stdout_eof() {
    let scratch = Scratch::new();
    let outer = job();
    let inner = job();
    let helper = helper(&scratch, &outer);
    let baseline = handle_count(&helper);
    let mut input = Pair::new(Direction::Write).unwrap();
    let mut output = Pair::new(Direction::Read).unwrap();
    let mut error = Pair::new(Direction::Read).unwrap();
    let event = unsafe {
        OwnedHandle::from_raw_handle(CreateEventW(None, true, false, PCWSTR::null()).unwrap().0)
    };
    let sources = [raw(&input.client), raw(&output.client), raw(&error.client)];
    let mut remote: Vec<_> = sources.iter().map(|&h| Remote::new(&helper, h)).collect();
    let mut excluded = Remote::new(&helper, raw(&event));
    let listed: Vec<_> = remote.iter().map(Remote::value).collect();
    let excluded_value = excluded.value();
    assert_eq!(handle_count(&helper), baseline + 4);
    for &source in &sources {
        assert_eq!(flags(source) & HANDLE_FLAG_INHERIT.0, 0);
    }
    let observer = spawn(
        &scratch.0,
        "helper-source-absent",
        Some(sources[1].0 as usize),
        &outer,
        None,
        &[],
        SpawnMode::Unrestricted,
    )
    .unwrap();
    observer.member(&outer);
    observer.resume();
    observer.exited_ok();
    scratch.wait("observer-done");
    let control = spawn(
        &scratch.0,
        "event-probe",
        None,
        &inner,
        Some(&helper),
        &[excluded_value],
        SpawnMode::Normal,
    )
    .unwrap();
    control.member(&outer);
    control.member(&inner);
    control.resume();
    control.exited_ok();
    assert_eq!(
        unsafe { WaitForSingleObject(raw(&event), 0) },
        WAIT_OBJECT_0
    );
    unsafe { ResetEvent(raw(&event)).unwrap() };
    scratch.publish(
        "listed-values",
        &listed
            .iter()
            .map(|h| (h.0 as usize).to_string())
            .collect::<Vec<_>>()
            .join(" "),
    );
    let target = spawn(
        &scratch.0,
        "helper-three-pipe",
        None,
        &inner,
        Some(&helper),
        &listed,
        SpawnMode::Normal,
    )
    .unwrap();
    target.member(&outer);
    target.member(&inner);
    assert_eq!(
        parent_pid(&target),
        unsafe { GetProcessId(raw(&helper.process)) } as usize
    );
    let suspended: Vec<_> = sources
        .iter()
        .map(|&s| matching_writers(&target, s))
        .collect();
    assert!(matching_writers(&target, raw(&event)).is_empty());
    for copy in &mut remote {
        copy.close().unwrap();
    }
    excluded.close().unwrap();
    for value in listed.iter().copied().chain([excluded_value]) {
        assert!(!remote_exists(&helper, value));
    }
    assert_eq!(handle_count(&helper), baseline);
    target.resume();
    wait_child_marker(&scratch, &target, "three-ready");
    let slots: Vec<usize> = fs::read_to_string(scratch.0.join("three-ready"))
        .unwrap()
        .split_whitespace()
        .map(|s| s.parse().unwrap())
        .collect();
    assert_eq!(slots.len(), 3);
    for i in 0..3 {
        let mut expected = vec![listed[i].0 as usize, slots[i]];
        expected.sort_unstable();
        assert_ne!(expected[0], expected[1]);
        assert_eq!(suspended[i], expected);
        let current = matching_writers(&target, sources[i]);
        assert_eq!(current, if i == 1 { expected } else { vec![slots[i]] });
    }
    assert_eq!(unsafe { WaitForSingleObject(raw(&event), 0) }, WAIT_TIMEOUT);
    assert_eq!(
        read(&mut output.server).unwrap(),
        Outcome::Completed(vec![b'o'])
    );
    assert_eq!(
        read(&mut error.server).unwrap(),
        Outcome::Completed(vec![b'e'])
    );
    drop(input.client);
    drop(output.client);
    drop(error.client);
    scratch.publish("three-close-slot", "close");
    wait_child_marker(&scratch, &target, "three-slot-closed");
    // Negative control: the listed handle alone suppresses EOF after the slot closes.
    let pending = AtomicBool::new(false);
    let cancel = AtomicBool::new(false);
    let result = thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let server = &mut output.server;
        let pending_ref = &pending;
        let cancel_ref = &cancel;
        scope.spawn(move || {
            let result = server.perform_next_with_pending_signal(
                vec![0; 1],
                Instant::now() + Duration::from_secs(10),
                cancel_ref,
                Duration::from_secs(3),
                pending_ref,
            );
            let _ = tx.send(result);
        });
        let _guard = CancelOnDrop(&cancel);
        let until = Instant::now() + TIMEOUT;
        while !pending.load(Ordering::Acquire) && Instant::now() < until {
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
            thread::sleep(Duration::from_millis(2));
        }
        assert!(pending.load(Ordering::Acquire));
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert_eq!(target.wait(0), WAIT_TIMEOUT);
        scratch.publish("three-close-listed", "close");
        wait_child_marker(&scratch, &target, "three-listed-closed");
        let result = rx.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(target.wait(0), WAIT_TIMEOUT);
        result
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(
        input
            .server
            .perform_next(
                vec![b'x'],
                Instant::now() + TIMEOUT,
                &AtomicBool::new(false),
                Duration::from_secs(3)
            )
            .unwrap()
            .outcome,
        Outcome::Completed(vec![b'x'])
    );
    wait_child_marker(&scratch, &target, "three-handshake");
    assert_eq!(
        read(&mut error.server).unwrap(),
        Outcome::Completed(vec![b'y'])
    );
    assert_eq!(target.wait(0), WAIT_TIMEOUT);
    scratch.publish("three-exit", "exit");
    target.exited_ok();
    assert_eq!(
        read(&mut error.server).unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert!(input
        .server
        .perform_next(
            vec![b'z'],
            Instant::now() + TIMEOUT,
            &AtomicBool::new(false),
            Duration::from_secs(3)
        )
        .is_err());
    wait_empty(&inner);
    unsafe { TerminateProcess(raw(&helper.process), 0).unwrap() };
    assert_eq!(helper.wait(5000), WAIT_OBJECT_0);
    wait_empty(&outer);
}

fn write_byte(server: &mut Server, byte: u8) {
    assert_eq!(
        server
            .perform_next(
                vec![byte],
                Instant::now() + TIMEOUT,
                &AtomicBool::new(false),
                Duration::from_secs(3),
            )
            .unwrap()
            .outcome,
        Outcome::Completed(vec![byte])
    );
}

#[test]
fn helper_unlisted_stdio_slots_normal_child() {
    let scratch = Scratch::new();
    let outer = job();
    let inner = job();
    let helper = helper(&scratch, &outer);
    let baseline = handle_count(&helper);
    let mut input = Pair::new(Direction::Write).unwrap();
    let mut output = Pair::new(Direction::Read).unwrap();
    let mut error = Pair::new(Direction::Read).unwrap();
    let listed_event = unsafe {
        OwnedHandle::from_raw_handle(CreateEventW(None, true, false, PCWSTR::null()).unwrap().0)
    };
    let excluded_event = unsafe {
        OwnedHandle::from_raw_handle(CreateEventW(None, true, false, PCWSTR::null()).unwrap().0)
    };
    let sources = [raw(&input.client), raw(&output.client), raw(&error.client)];
    for source in sources
        .into_iter()
        .chain([raw(&listed_event), raw(&excluded_event)])
    {
        assert_eq!(flags(source) & HANDLE_FLAG_INHERIT.0, 0);
    }
    let mut remote: Vec<_> = sources
        .iter()
        .copied()
        .chain([raw(&listed_event), raw(&excluded_event)])
        .map(|h| Remote::new(&helper, h))
        .collect();
    let values: Vec<_> = remote.iter().map(Remote::value).collect();
    assert_eq!(handle_count(&helper), baseline + 5);
    let observer = spawn(
        &scratch.0,
        "helper-source-absent",
        Some(sources[1].0 as usize),
        &outer,
        None,
        &[],
        SpawnMode::Unrestricted,
    )
    .unwrap();
    observer.member(&outer);
    observer.resume();
    observer.exited_ok();
    scratch.wait("observer-done");
    // Only the event is listed. The three pipe handles appear solely as the
    // STARTUPINFO stdio source values, addressed in the helper's table.
    let target = spawn(
        &scratch.0,
        "helper-stdio-only",
        None,
        &inner,
        Some(&helper),
        &values[..4],
        SpawnMode::Normal,
    )
    .expect("unlisted stdio creation");
    target.member(&outer);
    target.member(&inner);
    assert_eq!(parent_pid(&target), unsafe {
        GetProcessId(raw(&helper.process)) as usize
    });
    for (index, source) in sources.iter().enumerate() {
        let matches = matching_writers(&target, *source);
        println!(
            "unlisted stdio {index}: suspended matches={matches:?}, remote={:?}",
            values[index]
        );
        assert_eq!(matches.len(), 1, "slot must be the only target pipe handle");
    }
    assert_eq!(matching_writers(&target, raw(&listed_event)).len(), 1);
    assert!(matching_writers(&target, raw(&excluded_event)).is_empty());
    for copy in &mut remote {
        copy.close().unwrap();
    }
    for value in values {
        assert!(!remote_exists(&helper, value));
    }
    assert_eq!(handle_count(&helper), baseline);
    drop(input.client);
    drop(output.client);
    drop(error.client);
    target.resume();
    assert_eq!(
        read(&mut output.server).unwrap(),
        Outcome::Completed(vec![b'o'])
    );
    assert_eq!(
        read(&mut error.server).unwrap(),
        Outcome::Completed(vec![b'e'])
    );
    write_byte(&mut input.server, b'c');
    assert_eq!(
        read(&mut error.server).unwrap(),
        Outcome::Completed(vec![b'c'])
    );
    assert_eq!(
        read(&mut output.server).unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert_eq!(target.wait(0), WAIT_TIMEOUT);
    write_byte(&mut input.server, b'x');
    assert_eq!(
        read(&mut error.server).unwrap(),
        Outcome::Completed(vec![b'y'])
    );
    assert_eq!(target.wait(0), WAIT_TIMEOUT);
    write_byte(&mut input.server, b'q');
    target.exited_ok();
    assert_eq!(
        read(&mut error.server).unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert!(input
        .server
        .perform_next(
            vec![b'z'],
            Instant::now() + TIMEOUT,
            &AtomicBool::new(false),
            Duration::from_secs(3)
        )
        .is_err());
    wait_empty(&inner);
    unsafe { TerminateProcess(raw(&helper.process), 0).unwrap() };
    assert_eq!(helper.wait(5000), WAIT_OBJECT_0);
    wait_empty(&outer);
}

// Consume the original child ends and four helper duplicates on every return.
// A created target is owned immediately and never resumed on the error path.
fn fail_unlisted_stdio(
    scratch: &Scratch,
    helper: &Child,
    outer: &OwnedHandle,
    inner: &OwnedHandle,
    ends: [OwnedHandle; 3],
    phase: usize,
    values: &mut Vec<HANDLE>,
) -> io::Result<()> {
    let event = unsafe {
        OwnedHandle::from_raw_handle(CreateEventW(None, true, false, PCWSTR::null()).unwrap().0)
    };
    let mut remote = Vec::new();
    for (i, source) in ends.iter().chain([&event]).enumerate() {
        let copy = Remote::new(helper, raw(source));
        values.push(copy.value());
        remote.push(copy);
        if phase == i + 1 {
            return Err(io::Error::other("injected after duplication"));
        }
    }
    if phase == 5 {
        return match spawn(
            &scratch.0,
            "helper-stdio-only",
            None,
            inner,
            Some(helper),
            values,
            SpawnMode::MissingExe,
        ) {
            Ok(_) => panic!("nonexistent fixture unexpectedly started"),
            Err(e) => {
                assert_eq!(e.code(), windows::core::HRESULT::from_win32(2));
                Err(io::Error::other(e.to_string()))
            }
        };
    }
    let target = spawn(
        &scratch.0,
        "helper-stdio-only",
        None,
        inner,
        Some(helper),
        values,
        SpawnMode::Normal,
    )
    .map_err(|e| io::Error::other(e.to_string()))?;
    target.member(outer);
    target.member(inner);
    assert_eq!(parent_pid(&target), unsafe {
        GetProcessId(raw(&helper.process)) as usize
    });
    assert_eq!(target.wait(0), WAIT_TIMEOUT);
    Err(io::Error::other("injected after suspended creation"))
}

#[test]
fn helper_unlisted_stdio_failure_cleanup() {
    let scratch = Scratch::new();
    let outer = job();
    let inner = job();
    let helper = helper(&scratch, &outer);
    let baseline = handle_count(&helper);
    for phase in 1..=6 {
        let mut input = Pair::new(Direction::Write).unwrap();
        let mut output = Pair::new(Direction::Read).unwrap();
        let mut error = Pair::new(Direction::Read).unwrap();
        let mut values = Vec::new();
        assert!(fail_unlisted_stdio(
            &scratch,
            &helper,
            &outer,
            &inner,
            [input.client, output.client, error.client],
            phase,
            &mut values,
        )
        .is_err());
        assert_eq!(values.len(), phase.min(4));
        for value in values {
            assert!(!remote_exists(&helper, value));
        }
        assert_eq!(handle_count(&helper), baseline);
        wait_empty(&inner);
        assert_eq!(
            read(&mut output.server).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(
            read(&mut error.server).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert!(input
            .server
            .perform_next(
                vec![b'z'],
                Instant::now() + TIMEOUT,
                &AtomicBool::new(false),
                Duration::from_secs(3)
            )
            .is_err());
        assert_eq!(helper.wait(0), WAIT_TIMEOUT);
    }
    unsafe { TerminateProcess(raw(&helper.process), 0).unwrap() };
    assert_eq!(helper.wait(5000), WAIT_OBJECT_0);
    wait_empty(&outer);
}

// Consume all child ends, returning an error at each acquisition boundary.
// Guards drop on actual function return, including a suspended created target.
fn fail_three_pipe(
    scratch: &Scratch,
    helper: &Child,
    outer: &OwnedHandle,
    inner: &OwnedHandle,
    ends: [OwnedHandle; 3],
    phase: usize,
    values: &mut Vec<HANDLE>,
) -> io::Result<()> {
    let mut remote = Vec::new();
    for (i, source) in ends.iter().enumerate() {
        let copy = Remote::new(helper, raw(source));
        values.push(copy.value());
        assert!(remote_exists(helper, copy.value()));
        remote.push(copy);
        if phase == i + 1 {
            return Err(io::Error::other("injected after duplication"));
        }
    }
    if phase == 4 {
        return match spawn(
            &scratch.0,
            "helper-three-pipe",
            None,
            inner,
            Some(helper),
            values,
            SpawnMode::MissingExe,
        ) {
            Ok(_) => panic!("nonexistent fixture unexpectedly started"),
            Err(e) => {
                assert_eq!(e.code(), windows::core::HRESULT::from_win32(2));
                Err(io::Error::other(e.to_string()))
            }
        };
    }
    let target = spawn(
        &scratch.0,
        "helper-three-pipe",
        None,
        inner,
        Some(helper),
        values,
        SpawnMode::Normal,
    )
    .map_err(|e| io::Error::other(e.to_string()))?;
    target.member(outer);
    target.member(inner);
    assert_eq!(
        parent_pid(&target),
        unsafe { GetProcessId(raw(&helper.process)) } as usize
    );
    assert_eq!(target.wait(0), WAIT_TIMEOUT);
    Err(io::Error::other("injected after suspended creation"))
}

#[test]
fn helper_three_pipe_partial_and_create_failures_release_ends() {
    let scratch = Scratch::new();
    let outer = job();
    let inner = job();
    let helper = helper(&scratch, &outer);
    let baseline = handle_count(&helper);
    for phase in 1..=5 {
        let mut input = Pair::new(Direction::Write).unwrap();
        let mut output = Pair::new(Direction::Read).unwrap();
        let mut error = Pair::new(Direction::Read).unwrap();
        let mut values = Vec::new();
        assert!(fail_three_pipe(
            &scratch,
            &helper,
            &outer,
            &inner,
            [input.client, output.client, error.client],
            phase,
            &mut values
        )
        .is_err());
        assert_eq!(values.len(), phase.min(3));
        for value in values {
            assert!(!remote_exists(&helper, value));
        }
        assert_eq!(handle_count(&helper), baseline);
        wait_empty(&inner);
        assert_eq!(
            read(&mut output.server).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(
            read(&mut error.server).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert!(input
            .server
            .perform_next(
                vec![b'x'],
                Instant::now() + TIMEOUT,
                &AtomicBool::new(false),
                Duration::from_secs(3)
            )
            .is_err());
        assert_eq!(helper.wait(0), WAIT_TIMEOUT);
    }
    unsafe { TerminateProcess(raw(&helper.process), 0).unwrap() };
    assert_eq!(helper.wait(5000), WAIT_OBJECT_0);
    wait_empty(&inner);
    wait_empty(&outer);
}

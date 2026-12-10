//! Windows-only execution with creation-time job assignment. No shell or inherited
//! handles by default; the fixture feature also exercises an explicit stdio
//! handle list. It is not a pipe transport.
use std::{
    ffi::{OsStr, OsString},
    io,
    mem::{size_of, size_of_val},
    os::windows::ffi::OsStrExt,
    os::windows::io::{AsRawHandle, BorrowedHandle},
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use windows::{
    core::{BOOL, PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE, WAIT_OBJECT_0,
            WAIT_TIMEOUT,
        },
        System::{JobObjects::*, Threading::*},
    },
};

#[cfg(feature = "fixture")]
use std::os::windows::io::{AsHandle, OwnedHandle};

#[cfg_attr(not(feature = "fixture"), allow(dead_code))]
enum Stdio<'a> {
    Borrowed([BorrowedHandle<'a>; 3]),
    #[cfg(feature = "fixture")]
    Owned([OwnedHandle; 3]),
    #[cfg(feature = "fixture")]
    Hooked(
        [OwnedHandle; 3],
        &'a mut dyn for<'h> FnMut(BorrowedHandle<'h>) -> io::Result<()>,
    ),
}

pub struct Launch {
    pub executable: PathBuf,
    pub args: Vec<OsString>,
    pub working_directory: PathBuf,
    /// The whole environment; no ambient variables are inherited.
    pub environment: Vec<(OsString, OsString)>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Exited(u32),
    TimedOut,
    Cancelled,
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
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
fn win(e: windows::core::Error) -> io::Error {
    io::Error::other(e.to_string())
}
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
fn wide(s: &OsStr) -> io::Result<Vec<u16>> {
    let v: Vec<_> = s.encode_wide().collect();
    if v.contains(&0) {
        return Err(invalid("embedded NUL"));
    }
    Ok(v)
}
fn nul(s: &OsStr) -> io::Result<Vec<u16>> {
    let mut v = wide(s)?;
    v.push(0);
    Ok(v)
}
// Windows CRT argument quoting, including trailing slashes before the closing quote.
fn quote(v: &[u16], out: &mut Vec<u16>) {
    out.push(b'"' as u16);
    let mut slashes = 0;
    for &c in v {
        if c == b'\\' as u16 {
            slashes += 1;
            continue;
        }
        if c == b'"' as u16 {
            out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2 + 1));
        } else {
            out.extend(std::iter::repeat_n(b'\\' as u16, slashes));
        }
        out.push(c);
        slashes = 0;
    }
    out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
    out.push(b'"' as u16);
}

/// Runs with one deadline and a bounded cleanup wait. Never launches on unsupported
/// job association; no PID enumeration and no fallback to uncontained execution.
/// Cleanup errors take precedence over the requested outcome.
pub fn run(
    spec: &Launch,
    timeout: Duration,
    cancel: &AtomicBool,
    cleanup_timeout: Duration,
) -> io::Result<Outcome> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| invalid("timeout overflow"))?;
    run_inner(spec, deadline, cancel, cleanup_timeout, None)
}

/// Fixture-only plumbing probe: whitelist copies of exactly the three stdio
/// handles. This does not do I/O, enforce output limits, or implement RPC.
/// Temporarily inheritable copies can leak to a concurrent unrestricted spawn.
/// Do not use it to run Codex or as a production pipe transport.
#[cfg(feature = "fixture")]
pub fn run_fixture_stdio(
    spec: &Launch,
    timeout: Duration,
    cancel: &AtomicBool,
    cleanup_timeout: Duration,
    stdio: [BorrowedHandle<'_>; 3],
) -> io::Result<Outcome> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| invalid("timeout overflow"))?;
    run_fixture_stdio_until(spec, deadline, cancel, cleanup_timeout, stdio)
}

/// Fixture-only version accepting the exact deadline also used by pipe probes.
/// The borrowed client ends remain open until this call returns. This is not a
/// general transport, and the handle inheritance warning above still applies.
#[cfg(feature = "fixture")]
pub fn run_fixture_stdio_until(
    spec: &Launch,
    deadline: Instant,
    cancel: &AtomicBool,
    cleanup_timeout: Duration,
    stdio: [BorrowedHandle<'_>; 3],
) -> io::Result<Outcome> {
    run_inner(
        spec,
        deadline,
        cancel,
        cleanup_timeout,
        Some(Stdio::Borrowed(stdio)),
    )
}

/// Fixture-only ownership-transfer variant. The caller gives up all three
/// child-side handles; they are closed after creation (or on any early return).
/// Caller-held duplicates can still prevent EOF, and original handles are not
/// checked for inheritability. Use only in an isolated fixture process: no
/// concurrent unrestricted inheriting spawn in the same parent process may
/// occur while any inheritable source or duplicate exists. The handle list
/// protects this child, not unrelated concurrent children.
#[cfg(feature = "fixture")]
pub fn run_fixture_stdio_owned_until(
    spec: &Launch,
    deadline: Instant,
    cancel: &AtomicBool,
    cleanup_timeout: Duration,
    stdio: [OwnedHandle; 3],
) -> io::Result<Outcome> {
    run_inner(
        spec,
        deadline,
        cancel,
        cleanup_timeout,
        Some(Stdio::Owned(stdio)),
    )
}

/// Fixture-only instrumentation, called with the actual temporary stdout
/// duplicate open before creation. Deliberately exposes the inheritance race.
#[cfg(feature = "fixture")]
#[doc(hidden)]
pub fn run_fixture_stdio_owned_with_hook_until(
    spec: &Launch,
    deadline: Instant,
    cancel: &AtomicBool,
    cleanup_timeout: Duration,
    stdio: [OwnedHandle; 3],
    hook: &mut dyn for<'h> FnMut(BorrowedHandle<'h>) -> io::Result<()>,
) -> io::Result<Outcome> {
    run_inner(
        spec,
        deadline,
        cancel,
        cleanup_timeout,
        Some(Stdio::Hooked(stdio, hook)),
    )
}

#[cfg_attr(not(feature = "fixture"), allow(unused_mut))]
fn run_inner(
    spec: &Launch,
    deadline: Instant,
    cancel: &AtomicBool,
    cleanup_timeout: Duration,
    mut stdio: Option<Stdio<'_>>,
) -> io::Result<Outcome> {
    if cancel.load(Ordering::Acquire) {
        return Ok(Outcome::Cancelled);
    }
    if Instant::now() >= deadline {
        return Ok(Outcome::TimedOut);
    }
    if !spec.executable.is_absolute() || !spec.working_directory.is_absolute() {
        return Err(invalid(
            "absolute executable and working directory required",
        ));
    }
    let exe = nul(spec.executable.as_os_str())?;
    let cwd = nul(spec.working_directory.as_os_str())?;
    let mut command = Vec::new();
    quote(&exe[..exe.len() - 1], &mut command);
    for arg in &spec.args {
        command.push(b' ' as u16);
        quote(&wide(arg)?, &mut command);
    }
    command.push(0);
    let mut environment = Vec::new();
    let mut pairs = spec.environment.clone();
    pairs.sort_by_key(|(k, _)| k.to_string_lossy().to_uppercase());
    let mut previous = None;
    for (key, val) in pairs {
        let k = wide(&key)?;
        let v = wide(&val)?;
        if k.is_empty() || k.contains(&(b'=' as u16)) {
            return Err(invalid("invalid environment key"));
        }
        let folded = key.to_string_lossy().to_uppercase();
        if previous.as_ref() == Some(&folded) {
            return Err(invalid("duplicate environment key"));
        }
        previous = Some(folded);
        environment.extend(k);
        environment.push(b'=' as u16);
        environment.extend(v);
        environment.push(0);
    }
    environment.push(0);
    if environment.len() == 1 {
        environment.push(0);
    }
    unsafe {
        // Duplicate rather than changing the caller's handles' inheritability.
        // The copies stay alive through CreateProcessW and are closed immediately
        // afterward. Unrelated concurrent inheriting spawns remain a host concern.
        let mut inherited = Vec::new();
        if let Some(stdio) = &stdio {
            let sources: [BorrowedHandle<'_>; 3] = match stdio {
                Stdio::Borrowed(handles) => *handles,
                #[cfg(feature = "fixture")]
                Stdio::Owned(handles) => handles.each_ref().map(AsHandle::as_handle),
                #[cfg(feature = "fixture")]
                Stdio::Hooked(handles, _) => handles.each_ref().map(AsHandle::as_handle),
            };
            for source in sources {
                let mut copy = HANDLE::default();
                DuplicateHandle(
                    GetCurrentProcess(),
                    HANDLE(source.as_raw_handle()),
                    GetCurrentProcess(),
                    &mut copy,
                    0,
                    true,
                    DUPLICATE_SAME_ACCESS,
                )
                .map_err(win)?;
                inherited.push(Handle(copy));
            }
        }
        #[cfg(feature = "fixture")]
        if let Some(Stdio::Hooked(_, hook)) = &mut stdio {
            // `inherited` owns the duplicate throughout the callback.
            hook(BorrowedHandle::borrow_raw(inherited[1].0 .0))?;
        }
        let handles: Vec<HANDLE> = inherited.iter().map(|h| h.0).collect();
        let job = Handle(CreateJobObjectW(None, PCWSTR::null()).map_err(win)?);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of_val(&limits) as u32,
        )
        .map_err(win)?;
        let mut size = 0;
        let count = if handles.is_empty() { 1 } else { 2 };
        let _ = InitializeProcThreadAttributeList(None, count, None, &mut size);
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        // usize allocation ensures the opaque structure is naturally aligned.
        let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
        let ptr = LPPROC_THREAD_ATTRIBUTE_LIST(buffer.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(ptr), count, None, &mut size).map_err(win)?;
        let attrs = Attributes(ptr);
        // job.0 stays in place until the attribute list is destroyed.
        UpdateProcThreadAttribute(
            attrs.0,
            0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
            Some((&job.0 as *const HANDLE).cast()),
            size_of::<HANDLE>(),
            None,
            None,
        )
        .map_err(win)?;
        if !handles.is_empty() {
            UpdateProcThreadAttribute(
                attrs.0,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(handles.as_ptr().cast()),
                size_of_val(handles.as_slice()),
                None,
                None,
            )
            .map_err(win)?;
        }
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        if !handles.is_empty() {
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = handles[0];
            startup.StartupInfo.hStdOutput = handles[1];
            startup.StartupInfo.hStdError = handles[2];
        }
        startup.lpAttributeList = attrs.0;
        let mut info = PROCESS_INFORMATION::default();
        // Job list is applied by the OS before any child code runs. CREATE_SUSPENDED
        // permits an independent membership check before resuming.
        CreateProcessW(
            PCWSTR(exe.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            !handles.is_empty(),
            EXTENDED_STARTUPINFO_PRESENT
                | CREATE_SUSPENDED
                | CREATE_UNICODE_ENVIRONMENT
                | CREATE_NO_WINDOW,
            Some(environment.as_ptr().cast()),
            PCWSTR(cwd.as_ptr()),
            &startup.StartupInfo,
            &mut info,
        )
        .map_err(win)?;
        // Own both returned handles before releasing any creation inputs.
        let process = Handle(info.hProcess);
        let thread = Handle(info.hThread);
        drop(attrs);
        drop(inherited);
        // Owned originals are not needed after creation. Keep the job and the
        // child's own inherited copies alive, but don't retain a parent writer.
        #[cfg(feature = "fixture")]
        drop(stdio);
        let mut member = BOOL(0);
        // If verification fails the job's kill-on-close and explicit termination
        // handle normal failures; don't resume an unverified child.
        if let Err(e) = IsProcessInJob(process.0, Some(job.0), &mut member) {
            terminate_unverified(process.0, cleanup_timeout)?;
            return Err(win(e));
        }
        if !member.as_bool() {
            terminate_unverified(process.0, cleanup_timeout)?;
            return Err(io::Error::other("created child is not in its job"));
        }
        if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
            let reason = if cancel.load(Ordering::Acquire) {
                Outcome::Cancelled
            } else {
                Outcome::TimedOut
            };
            cleanup(job.0, cleanup_timeout)?;
            return Ok(reason);
        }
        if ResumeThread(thread.0) == u32::MAX {
            let err = io::Error::last_os_error();
            cleanup(job.0, cleanup_timeout)?;
            return Err(err);
        }
        let outcome = loop {
            if cancel.load(Ordering::Acquire) {
                break Ok(Outcome::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break Ok(Outcome::TimedOut);
            }
            let ms = remaining.as_millis().clamp(1, 10) as u32;
            let result = WaitForSingleObject(process.0, ms);
            if result == WAIT_OBJECT_0 {
                let mut code = 0;
                break GetExitCodeProcess(process.0, &mut code)
                    .map_err(win)
                    .map(|()| Outcome::Exited(code));
            }
            if result != WAIT_TIMEOUT {
                break Err(io::Error::last_os_error());
            }
        };
        cleanup(job.0, cleanup_timeout)?;
        outcome
    }
}
unsafe fn terminate_unverified(process: HANDLE, timeout: Duration) -> io::Result<()> {
    TerminateProcess(process, 1).map_err(|e| {
        io::Error::other(format!(
            "unverified suspended child termination failed: {e}"
        ))
    })?;
    let millis = timeout.as_millis().min((u32::MAX - 1) as u128) as u32;
    match WaitForSingleObject(process, millis) {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_TIMEOUT => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "unverified suspended child termination not observed",
        )),
        _ => Err(io::Error::last_os_error()),
    }
}
unsafe fn cleanup(job: HANDLE, timeout: Duration) -> io::Result<()> {
    TerminateJobObject(job, 1).map_err(win)?;
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| invalid("cleanup timeout overflow"))?;
    loop {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        QueryInformationJobObject(
            Some(job),
            JobObjectBasicAccountingInformation,
            (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
            size_of_val(&info) as u32,
            None,
        )
        .map_err(win)?;
        if info.ActiveProcesses == 0 {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "job cleanup did not complete",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

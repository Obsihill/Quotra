//! Fixture-only native overlapped I/O probes, with sequential reuse.
//! Not secure pipe provisioning, a subprocess launcher, or an RPC transport.
use std::{
    cell::UnsafeCell,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant},
};
use windows::{
    core::{HRESULT, PCWSTR},
    Win32::{
        Foundation::{
            ERROR_BROKEN_PIPE, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_NOT_FOUND,
            ERROR_OPERATION_ABORTED, GENERIC_READ, GENERIC_WRITE, HANDLE,
        },
        Storage::FileSystem::{
            CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
            FILE_SHARE_MODE, OPEN_EXISTING, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND,
        },
        System::{
            Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT},
            Threading::CreateEventW,
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        },
    },
};

const MAX_IO: usize = 1024 * 1024;
/// Maximum aggregate bytes returned by a single fixture budgeted reader.
pub const MAX_READER_BYTES: usize = 4 * 1024 * 1024;
static NEXT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
pub enum Direction {
    Read,
    Write,
}

/// The client handle is intended only for a synthetic fixture child. Names and
/// default ACL are not a security boundary; never pass secrets to these pipes.
pub struct Pair {
    pub server: Server,
    pub client: OwnedHandle,
}
pub struct Server {
    handle: OwnedHandle,
    direction: Direction,
    poisoned: bool,
}

/// Sequential, fixture-only stdout reader with a cumulative byte budget.
/// This owns the server so its budget cannot be reset on the same pipe. Bytes
/// are charged when read, including any suffix a caller chooses not to parse.
/// It cannot drain stdout while a write is pending and is not a transport.
pub struct BudgetedReader {
    server: Server,
    remaining: usize,
    chunk: usize,
}

impl BudgetedReader {
    pub fn new(server: Server, budget: usize, chunk: usize) -> io::Result<Self> {
        if !matches!(server.direction, Direction::Read)
            || budget == 0
            || budget > MAX_READER_BYTES
            || chunk == 0
            || chunk > MAX_IO
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid reader budget, chunk, or direction",
            ));
        }
        Ok(Self {
            server,
            remaining: budget,
            chunk,
        })
    }

    pub fn remaining(&self) -> usize {
        self.remaining
    }

    /// Requests no more than the remaining budget. Once exhausted, another
    /// read fails without issuing I/O. Timeout, cancellation and any I/O error
    /// poison the underlying server as in `perform_next`.
    pub fn read_next(
        &mut self,
        deadline: Instant,
        cancel: &AtomicBool,
        cleanup_timeout: Duration,
    ) -> io::Result<Report> {
        if self.server.poisoned {
            return Err(io::Error::other("fixture pipe is poisoned"));
        }
        if self.remaining == 0 {
            return Err(io::Error::other("fixture output budget exhausted"));
        }
        let report = self.server.perform_next(
            vec![0; self.chunk.min(self.remaining)],
            deadline,
            cancel,
            cleanup_timeout,
        )?;
        if let Outcome::Completed(bytes) = &report.outcome {
            if bytes.is_empty() {
                self.server.poisoned = true;
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "empty fixture read",
                ));
            }
            self.remaining -= bytes.len();
        }
        Ok(report)
    }
}

fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}
fn win(e: windows::core::Error) -> io::Error {
    io::Error::other(e.to_string())
}
fn code(e: &windows::core::Error, value: u32) -> bool {
    e.code() == HRESULT::from_win32(value)
}

impl Pair {
    pub fn new(direction: Direction) -> io::Result<Self> {
        let name = format!(
            r"\\.\pipe\quotra-fixture-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let (access, client_access) = match direction {
            Direction::Read => (PIPE_ACCESS_INBOUND, GENERIC_WRITE.0),
            Direction::Write => (PIPE_ACCESS_OUTBOUND, GENERIC_READ.0),
        };
        unsafe {
            let server = CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                access | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                0,
                None,
            );
            if server.is_invalid() {
                return Err(io::Error::last_os_error());
            }
            let server = OwnedHandle::from_raw_handle(server.0);
            // Opening the client after creation establishes the connection before
            // I/O; no pending ConnectNamedPipe operation is issued.
            let client = CreateFileW(
                PCWSTR(name.as_ptr()),
                client_access,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                Default::default(),
                None,
            )
            .map_err(win)?;
            Ok(Self {
                server: Server {
                    handle: server,
                    direction,
                    poisoned: false,
                },
                client: OwnedHandle::from_raw_handle(client.0),
            })
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Completed(Vec<u8>),
    TimedOut,
    Cancelled,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Completion {
    Success(usize),
    Aborted,
    BrokenPipe,
}
#[derive(Debug)]
pub struct Report {
    pub outcome: Outcome,
    pub was_pending: bool,
    pub completion: Option<Completion>,
}

// Its heap address, event, handle and buffer must remain stable until completion.
struct Storage {
    handle: OwnedHandle,
    _event: OwnedHandle,
    overlapped: UnsafeCell<OVERLAPPED>,
    buffer: Vec<u8>,
}
struct Guard {
    storage: Option<Box<Storage>>,
    pending: bool,
}
impl Drop for Guard {
    fn drop(&mut self) {
        if self.pending {
            // Safety over resource reclamation: if completion cannot be observed,
            // retain ALL kernel-referenced memory and handles until process exit.
            if let Some(storage) = self.storage.take() {
                Box::leak(storage);
            }
        }
    }
}

impl Server {
    /// Sequential fixture probes on the same pipe. Each operation owns a duplicate
    /// handle; ambiguous completion leaks that duplicate and its storage. After
    /// any error, timeout or cancellation this server is poisoned, because a
    /// partial transfer or still-pending operation makes further use ambiguous.
    /// This does not service the opposite direction concurrently and is not an
    /// RPC transport. It provides no hard bound on synchronous Windows calls.
    pub fn perform_next(
        &mut self,
        bytes: Vec<u8>,
        deadline: Instant,
        cancel: &AtomicBool,
        cleanup_timeout: Duration,
    ) -> io::Result<Report> {
        self.perform_next_inner(bytes, deadline, cancel, cleanup_timeout, None)
    }

    /// Like `perform_next`, but signals when issuing the operation returns
    /// `ERROR_IO_PENDING`. The caller must give this operation its own flag,
    /// initially false. The flag is not reset and does not prove the operation
    /// is *still* pending when observed; completion can race the observer.
    /// This is fixture instrumentation, not an asynchronous operation handle.
    pub fn perform_next_with_pending_signal(
        &mut self,
        bytes: Vec<u8>,
        deadline: Instant,
        cancel: &AtomicBool,
        cleanup_timeout: Duration,
        pending_signal: &AtomicBool,
    ) -> io::Result<Report> {
        self.perform_next_inner(
            bytes,
            deadline,
            cancel,
            cleanup_timeout,
            Some(pending_signal),
        )
    }

    fn perform_next_inner(
        &mut self,
        bytes: Vec<u8>,
        deadline: Instant,
        cancel: &AtomicBool,
        cleanup_timeout: Duration,
        pending_signal: Option<&AtomicBool>,
    ) -> io::Result<Report> {
        if self.poisoned {
            return Err(io::Error::other("fixture pipe is poisoned"));
        }
        self.poisoned = true; // also stays poisoned on unwinding
        let handle = self.handle.try_clone()?;
        let report = Server {
            handle,
            direction: self.direction,
            poisoned: false,
        }
        .perform_inner(bytes, deadline, cancel, cleanup_timeout, pending_signal)?;
        if matches!(report.outcome, Outcome::Completed(_)) {
            self.poisoned = false;
        }
        Ok(report)
    }

    /// One operation only. `bytes` is the input for writes and a preallocated,
    /// nonempty, length-bounded buffer for reads. The handle is consumed.
    /// The same absolute deadline can be passed to several sequential probes.
    /// On unobservable completion this intentionally leaks and returns an error.
    pub fn perform(
        self,
        bytes: Vec<u8>,
        deadline: Instant,
        cancel: &AtomicBool,
        cleanup_timeout: Duration,
    ) -> io::Result<Report> {
        self.perform_inner(bytes, deadline, cancel, cleanup_timeout, None)
    }

    fn perform_inner(
        self,
        bytes: Vec<u8>,
        deadline: Instant,
        cancel: &AtomicBool,
        cleanup_timeout: Duration,
        pending_signal: Option<&AtomicBool>,
    ) -> io::Result<Report> {
        if self.poisoned {
            return Err(io::Error::other("fixture pipe is poisoned"));
        }
        if bytes.is_empty()
            || bytes.len() > MAX_IO
            || Instant::now().checked_add(cleanup_timeout).is_none()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid buffer or cleanup timeout",
            ));
        }
        if cancel.load(Ordering::Acquire) {
            return Ok(Report {
                outcome: Outcome::Cancelled,
                was_pending: false,
                completion: None,
            });
        }
        if Instant::now() >= deadline {
            return Ok(Report {
                outcome: Outcome::TimedOut,
                was_pending: false,
                completion: None,
            });
        }
        unsafe {
            let event = CreateEventW(None, true, false, PCWSTR::null()).map_err(win)?;
            let event = OwnedHandle::from_raw_handle(event.0);
            let mut guard = Guard {
                storage: Some(Box::new(Storage {
                    handle: self.handle,
                    overlapped: UnsafeCell::new(OVERLAPPED {
                        hEvent: raw(&event),
                        ..Default::default()
                    }),
                    _event: event,
                    buffer: bytes,
                })),
                pending: true,
            };
            let s = guard.storage.as_mut().unwrap();
            let started = match self.direction {
                Direction::Read => ReadFile(
                    raw(&s.handle),
                    Some(&mut s.buffer),
                    None,
                    Some(s.overlapped.get()),
                ),
                Direction::Write => WriteFile(
                    raw(&s.handle),
                    Some(&s.buffer),
                    None,
                    Some(s.overlapped.get()),
                ),
            };
            let was_pending = match started {
                Ok(()) => false,
                Err(e) if code(&e, ERROR_IO_PENDING.0) => {
                    if let Some(signal) = pending_signal {
                        signal.store(true, Ordering::Release);
                    }
                    true
                }
                Err(e) if code(&e, ERROR_BROKEN_PIPE.0) => {
                    guard.pending = false;
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "I/O completion: BrokenPipe",
                    ));
                }
                Err(e) => {
                    guard.pending = false;
                    return Err(win(e));
                }
            };
            let mut requested: Option<(Outcome, Instant)> = None;
            let mut cancel_error = None;
            loop {
                let s = guard.storage.as_ref().unwrap();
                let mut count = 0;
                let finished =
                    GetOverlappedResult(raw(&s.handle), s.overlapped.get(), &mut count, false);
                let completion = match finished {
                    Ok(()) => Some(Completion::Success(count as usize)),
                    Err(ref e) if code(e, ERROR_IO_INCOMPLETE.0) => None,
                    Err(ref e) if code(e, ERROR_OPERATION_ABORTED.0) => Some(Completion::Aborted),
                    Err(ref e) if code(e, ERROR_BROKEN_PIPE.0) => Some(Completion::BrokenPipe),
                    Err(e) => {
                        // A surprising status is not treated as proof that the
                        // kernel is finished. Request cancellation, then retain
                        // everything regardless of the cancellation result.
                        let cancellation = CancelIoEx(raw(&s.handle), Some(s.overlapped.get()));
                        return Err(io::Error::other(format!("completion ambiguous; storage retained: {e}; cancellation: {cancellation:?}")));
                    }
                };
                if let Some(completion) = completion {
                    guard.pending = false;
                    if let Some(e) = cancel_error {
                        return Err(e);
                    }
                    let outcome = if let Some((reason, _)) = requested {
                        reason
                    } else {
                        match completion {
                            Completion::Success(n)
                                if n <= guard.storage.as_ref().unwrap().buffer.len() =>
                            {
                                let mut buffer =
                                    std::mem::take(&mut guard.storage.as_mut().unwrap().buffer);
                                buffer.truncate(n);
                                Outcome::Completed(buffer)
                            }
                            Completion::BrokenPipe => {
                                return Err(io::Error::new(
                                    io::ErrorKind::BrokenPipe,
                                    "I/O completion: BrokenPipe",
                                ));
                            }
                            _ => {
                                return Err(io::Error::other(format!(
                                    "I/O completion: {completion:?}"
                                )))
                            }
                        }
                    };
                    return Ok(Report {
                        outcome,
                        was_pending,
                        completion: Some(completion),
                    });
                }
                if requested.is_none() {
                    let reason = if cancel.load(Ordering::Acquire) {
                        Some(Outcome::Cancelled)
                    } else if Instant::now() >= deadline {
                        Some(Outcome::TimedOut)
                    } else {
                        None
                    };
                    if let Some(reason) = reason {
                        let s = guard.storage.as_ref().unwrap();
                        if let Err(e) = CancelIoEx(raw(&s.handle), Some(s.overlapped.get())) {
                            if !code(&e, ERROR_NOT_FOUND.0) {
                                cancel_error =
                                    Some(io::Error::other(format!("CancelIoEx failed: {e}")));
                            }
                        }
                        let until =
                            Instant::now().checked_add(cleanup_timeout).ok_or_else(|| {
                                io::Error::other("cleanup deadline overflow; storage retained")
                            })?;
                        requested = Some((reason, until));
                        // Poll once after requesting cancellation, even when the
                        // cleanup window is zero; cancellation itself proves nothing.
                        continue;
                    }
                }
                if requested
                    .as_ref()
                    .is_some_and(|(_, until)| Instant::now() >= *until)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "I/O cleanup not observed; storage retained",
                    ));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

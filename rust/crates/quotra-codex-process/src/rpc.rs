//! Cooperative, bounded single-request JSON-line RPC state machine.
//!
//! This module performs no I/O and launches no processes. It does not make
//! synchronous pipes cancellable; callers must drive it with independently
//! bounded, cancellable I/O and retain/clean up the associated process job.
use serde_json::Value;
use std::{
    io::{self, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

/// Maximum JSON payload bytes per line, excluding the newline.
pub const MAX_FRAME: usize = 4 * 1024 * 1024;
/// Maximum bytes accepted in one receive step; the caller retains the rest.
pub const MAX_CHUNK: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidRequest,
    FrameTooLarge,
    InvalidJson,
    RemoteError,
    MissingResult,
    UnexpectedEof,
    InvalidProgress,
    Timeout,
    Cancelled,
}

#[derive(Debug)]
enum State {
    Writing,
    Reading,
    Complete(Value),
    Failed(Error),
}

/// One request and one matching response. No threads, handles, or I/O are owned.
/// All operations are cooperative; a caller that stops polling cannot be woken.
pub struct Exchange {
    id: i64,
    deadline: Instant,
    max_frame: usize,
    output: Vec<u8>,
    written: usize,
    input: Vec<u8>,
    state: State,
}

struct LimitedWriter {
    bytes: Vec<u8>,
    limit: usize,
    overflow: bool,
}
impl Write for LimitedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            self.overflow = true;
            return Err(io::Error::other("frame limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_frame(value: &Value, max_frame: usize) -> Result<Vec<u8>, Error> {
    let mut writer = LimitedWriter {
        bytes: Vec::with_capacity(max_frame + 1),
        limit: max_frame,
        overflow: false,
    };
    if serde_json::to_writer(&mut writer, value).is_err() {
        return Err(if writer.overflow {
            Error::FrameTooLarge
        } else {
            Error::InvalidRequest
        });
    }
    writer.bytes.push(b'\n');
    Ok(writer.bytes)
}

impl Exchange {
    /// `deadline` must be shared across all requests in a session, not restarted
    /// per request. Frame limit excludes LF and is capped at MAX_FRAME.
    pub fn new(request: &Value, deadline: Instant, max_frame: usize) -> Result<Self, Error> {
        Self::new_with_prefix(None, request, deadline, max_frame)
    }

    /// Optionally send one notification before the request, as the provider
    /// does with `initialized` immediately before `account/read`.
    pub fn new_with_prefix(
        notification: Option<&Value>,
        request: &Value,
        deadline: Instant,
        max_frame: usize,
    ) -> Result<Self, Error> {
        if max_frame == 0 || max_frame > MAX_FRAME {
            return Err(Error::InvalidRequest);
        }
        let id = request
            .get("id")
            .and_then(Value::as_i64)
            .ok_or(Error::InvalidRequest)?;
        if !request.get("method").is_some_and(Value::is_string) {
            return Err(Error::InvalidRequest);
        }
        let mut output = if let Some(value) = notification {
            if value.get("id").is_some() || !value.get("method").is_some_and(Value::is_string) {
                return Err(Error::InvalidRequest);
            }
            encode_frame(value, max_frame)?
        } else {
            Vec::new()
        };
        output.extend_from_slice(&encode_frame(request, max_frame)?);
        Ok(Self {
            id,
            deadline,
            max_frame,
            output,
            written: 0,
            input: Vec::with_capacity(max_frame),
            state: State::Writing,
        })
    }

    /// Returns the unwritten bytes, or an empty slice when ready to read or done.
    /// The caller must not perform a potentially blocking write on this thread.
    pub fn pending_write(&mut self, cancel: &AtomicBool) -> Result<&[u8], Error> {
        self.check(cancel)?;
        if matches!(self.state, State::Writing) {
            Ok(&self.output[self.written..])
        } else {
            Ok(&[])
        }
    }

    /// Report only bytes actually written; a short write is not a complete frame.
    pub fn wrote(&mut self, n: usize, cancel: &AtomicBool) -> Result<(), Error> {
        self.check(cancel)?;
        if !matches!(self.state, State::Writing) || n == 0 || n > self.output.len() - self.written {
            return self.fail(Error::InvalidProgress);
        }
        self.written += n;
        if self.written == self.output.len() {
            self.state = State::Reading;
        }
        Ok(())
    }

    /// Consume a bounded chunk. Returns bytes consumed, including a terminating
    /// LF if the matching response completes. Keep any unconsumed suffix for the
    /// next request. Unmatched ids and notifications are ignored like provider.
    pub fn receive(&mut self, bytes: &[u8], cancel: &AtomicBool) -> Result<usize, Error> {
        self.check(cancel)?;
        if !matches!(self.state, State::Reading) || bytes.len() > MAX_CHUNK {
            return self.fail(Error::InvalidProgress);
        }
        for (index, &byte) in bytes.iter().enumerate() {
            // Check even during notification floods; no I/O occurs here.
            self.check(cancel)?;
            if byte == b'\n' {
                let parsed = serde_json::from_slice::<Value>(&self.input);
                self.input.clear();
                self.check(cancel)?;
                let value = match parsed {
                    Ok(v) => v,
                    Err(_) => return self.fail(Error::InvalidJson),
                };
                if value.get("id").and_then(Value::as_i64) != Some(self.id) {
                    continue;
                }
                if value.get("error").is_some() {
                    return self.fail(Error::RemoteError);
                }
                let Some(result) = value.get("result") else {
                    return self.fail(Error::MissingResult);
                };
                self.state = State::Complete(result.clone());
                return Ok(index + 1);
            }
            if self.input.len() == self.max_frame {
                return self.fail(Error::FrameTooLarge);
            }
            self.input.push(byte);
        }
        Ok(bytes.len())
    }

    pub fn eof(&mut self, cancel: &AtomicBool) -> Result<(), Error> {
        self.check(cancel)?;
        if matches!(self.state, State::Complete(_)) {
            Ok(())
        } else {
            self.fail(Error::UnexpectedEof)
        }
    }

    /// Drive this even while I/O is pending; returns the result only once ready.
    pub fn result(&mut self, cancel: &AtomicBool) -> Result<Option<&Value>, Error> {
        self.check(cancel)?;
        match &self.state {
            State::Complete(value) => Ok(Some(value)),
            _ => Ok(None),
        }
    }

    fn check(&mut self, cancel: &AtomicBool) -> Result<(), Error> {
        if let State::Failed(e) = self.state {
            return Err(e);
        }
        // Once a response is accepted, later cancellation does not erase it.
        if matches!(self.state, State::Complete(_)) {
            return Ok(());
        }
        if cancel.load(Ordering::Acquire) {
            return self.fail(Error::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return self.fail(Error::Timeout);
        }
        Ok(())
    }
    fn fail<T>(&mut self, error: Error) -> Result<T, Error> {
        self.state = State::Failed(error);
        Err(error)
    }
}

/// Construct a shared deadline without overflowing Instant.
pub fn deadline_after(timeout: Duration) -> Option<Instant> {
    Instant::now().checked_add(timeout)
}

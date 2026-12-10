//! In-memory fixture framing, not an operating-system process backend.
//!
//! The caller supplies every byte and lifecycle event. In particular, EOF,
//! exit, cancellation and timeout events are assertions, not observations made
//! by this module. Never use these types as proof of process cleanup or as a
//! replacement for a terminal renderer.
use crate::{
    contains_unattended_dialog, parse_auth_status, parse_usage_capture, AuthError, AuthStatus,
    Usage, MAX_AUTH_BYTES, MAX_CAPTURE_BYTES,
};
use chrono::{DateTime, Utc};

/// Categorical only: never contains captured bytes, paths, or identifiers.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum CaptureError {
    TooLarge,
    Incomplete,
    InvalidUtf8,
    Protocol,
    Cancelled,
    TimedOut,
    ReadFailed,
    Allocation,
    Dialog,
    InvalidScreen,
    Auth(AuthError),
}

/// Failure events are deliberately explicit; no clock or cancellation source
/// is read here. The first failure permanently poisons the capture.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum FixtureFailure {
    Cancelled,
    TimedOut,
    ReadFailed,
}
impl From<FixtureFailure> for CaptureError {
    fn from(value: FixtureFailure) -> Self {
        match value {
            FixtureFailure::Cancelled => Self::Cancelled,
            FixtureFailure::TimedOut => Self::TimedOut,
            FixtureFailure::ReadFailed => Self::ReadFailed,
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum AuthStream {
    Stdout,
    Stderr,
}

struct Buffer {
    bytes: Vec<u8>,
    closed: bool,
}
impl Buffer {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            closed: false,
        }
    }
}

/// In-memory model of the two auth pipes. Sum of retained raw stdout and stderr
/// lengths is capped at 32 KiB. EOF and exit are supplied by the fixture driver;
/// they do not prove that any OS process exited or pipe was drained.
/// No methods expose captured raw data. `Debug` is intentionally redacted.
pub struct FixtureAuthCapture {
    stdout: Buffer,
    stderr: Buffer,
    exit: Option<i32>,
    failure: Option<CaptureError>,
}
impl std::fmt::Debug for FixtureAuthCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FixtureAuthCapture([redacted])")
    }
}
impl Default for FixtureAuthCapture {
    fn default() -> Self {
        Self::new()
    }
}
impl FixtureAuthCapture {
    pub fn new() -> Self {
        Self {
            stdout: Buffer::new(),
            stderr: Buffer::new(),
            exit: None,
            failure: None,
        }
    }

    fn poison(&mut self, error: CaptureError) -> CaptureError {
        *self.failure.get_or_insert(error)
    }

    /// Appends one synthetic chunk. Both streams share one raw-byte budget.
    pub fn push(&mut self, stream: AuthStream, data: &[u8]) -> Result<(), CaptureError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let closed = match stream {
            AuthStream::Stdout => self.stdout.closed,
            AuthStream::Stderr => self.stderr.closed,
        };
        if closed {
            return Err(self.poison(CaptureError::Protocol));
        }
        let remaining = MAX_AUTH_BYTES - self.stdout.bytes.len() - self.stderr.bytes.len();
        if data.len() > remaining {
            return Err(self.poison(CaptureError::TooLarge));
        }
        let buffer = match stream {
            AuthStream::Stdout => &mut self.stdout,
            AuthStream::Stderr => &mut self.stderr,
        };
        if buffer.bytes.try_reserve_exact(data.len()).is_err() {
            return Err(self.poison(CaptureError::Allocation));
        }
        buffer.bytes.extend_from_slice(data);
        Ok(())
    }

    pub fn eof(&mut self, stream: AuthStream) -> Result<(), CaptureError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let buffer = match stream {
            AuthStream::Stdout => &mut self.stdout,
            AuthStream::Stderr => &mut self.stderr,
        };
        if buffer.closed {
            return Err(self.poison(CaptureError::Protocol));
        }
        buffer.closed = true;
        Ok(())
    }

    /// Exit may arrive before either EOF: buffered pipe data can follow exit.
    pub fn exit(&mut self, code: i32) -> Result<(), CaptureError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        if self.exit.is_some() {
            return Err(self.poison(CaptureError::Protocol));
        }
        self.exit = Some(code);
        Ok(())
    }

    pub fn fail(&mut self, failure: FixtureFailure) -> CaptureError {
        self.poison(failure.into())
    }

    /// Consumes the fixture, requires both EOFs and an exit, then parses stdout.
    /// Strict UTF-8 on *both* pipes intentionally differs from C# replacement.
    pub fn finish(
        self,
        same_config: impl FnOnce(&str) -> bool,
    ) -> Result<AuthStatus, CaptureError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let code = self.exit.ok_or(CaptureError::Incomplete)?;
        if !self.stdout.closed || !self.stderr.closed {
            return Err(CaptureError::Incomplete);
        }
        let stdout =
            std::str::from_utf8(&self.stdout.bytes).map_err(|_| CaptureError::InvalidUtf8)?;
        std::str::from_utf8(&self.stderr.bytes).map_err(|_| CaptureError::InvalidUtf8)?;
        parse_auth_status(stdout, code, same_config).map_err(CaptureError::Auth)
    }
}

/// Assembles a single *already-rendered* synthetic screen, not ConPTY bytes.
/// Closing is a caller-supplied frame marker, not an OS pipe EOF observation.
/// No raw bytes are exposed and `Debug` is redacted.
pub struct FixtureScreenCapture {
    screen: Buffer,
    failure: Option<CaptureError>,
}
impl std::fmt::Debug for FixtureScreenCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FixtureScreenCapture([redacted])")
    }
}
impl Default for FixtureScreenCapture {
    fn default() -> Self {
        Self::new()
    }
}
impl FixtureScreenCapture {
    pub fn new() -> Self {
        Self {
            screen: Buffer::new(),
            failure: None,
        }
    }
    fn poison(&mut self, error: CaptureError) -> CaptureError {
        *self.failure.get_or_insert(error)
    }
    pub fn push(&mut self, data: &[u8]) -> Result<(), CaptureError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        if self.screen.closed {
            return Err(self.poison(CaptureError::Protocol));
        }
        if data.len() > MAX_CAPTURE_BYTES - self.screen.bytes.len() {
            return Err(self.poison(CaptureError::TooLarge));
        }
        if self.screen.bytes.try_reserve_exact(data.len()).is_err() {
            return Err(self.poison(CaptureError::Allocation));
        }
        self.screen.bytes.extend_from_slice(data);
        Ok(())
    }
    pub fn close(&mut self) -> Result<(), CaptureError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        if self.screen.closed {
            return Err(self.poison(CaptureError::Protocol));
        }
        self.screen.closed = true;
        Ok(())
    }
    pub fn fail(&mut self, failure: FixtureFailure) -> CaptureError {
        self.poison(failure.into())
    }
    /// Parsing here cannot prove a real command was sent or a screen rendered.
    pub fn finish(self, captured_at: DateTime<Utc>) -> Result<Usage, CaptureError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        if !self.screen.closed {
            return Err(CaptureError::Incomplete);
        }
        let screen =
            std::str::from_utf8(&self.screen.bytes).map_err(|_| CaptureError::InvalidUtf8)?;
        if contains_unattended_dialog(screen) {
            return Err(CaptureError::Dialog);
        }
        parse_usage_capture(screen, captured_at).ok_or(CaptureError::InvalidScreen)
    }
}

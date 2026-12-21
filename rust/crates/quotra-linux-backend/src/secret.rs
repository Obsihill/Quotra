//! Read-only Secret Service access. No key mutations or file fallback.
use quotra_providers::{
    auth::{CredentialStore, COMMAND_CODE_RESOURCE, OPENCODE_RESOURCE},
    ProviderError,
};
use std::{
    ffi::{OsStr, OsString},
    io::Read,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const HELPER: &str = include_str!("secret_helper.py");
const FOUND: &[u8] = b"QSS1F\n";
const MISSING: &[u8] = b"QSS1M\n";
const MAX_SECRET: usize = 8192;
const MAX_OUTPUT: usize = MAX_SECRET + FOUND.len();
const DEADLINE: Duration = Duration::from_secs(5);

pub(crate) struct SecretService;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Unavailable,
    Locked,
    Duplicate,
    Unsupported,
    Owner,
    Timeout,
    Invalid,
    Oversize,
}

impl Failure {
    fn from_status(code: Option<i32>) -> Self {
        match code {
            Some(12) => Self::Locked,
            Some(13) => Self::Duplicate,
            Some(14) => Self::Unsupported,
            Some(15) => Self::Owner,
            Some(16) => Self::Timeout,
            Some(17) => Self::Invalid,
            Some(18) => Self::Oversize,
            _ => Self::Unavailable,
        }
    }

    fn provider_error(self) -> ProviderError {
        let message = match self {
            Self::Unavailable => "Secret Service unavailable",
            Self::Locked => "Secret Service item locked",
            Self::Duplicate => "Secret Service duplicate items",
            Self::Unsupported => "Secret Service unsupported",
            Self::Owner => "Secret Service owner changed",
            Self::Timeout => "Secret Service timed out",
            Self::Invalid => "Secret Service item invalid",
            Self::Oversize => "Secret Service item oversized",
        };
        ProviderError(message.into())
    }
}

fn selector(resource: &str) -> Option<&'static str> {
    match resource {
        COMMAND_CODE_RESOURCE => Some("commandcode"),
        OPENCODE_RESOURCE => Some("opencode-go"),
        "Quotra.OpenAI.Usage.v1" => Some("openai-credit"),
        _ => None,
    }
}

// If the desktop does not export a bus address, use the standard systemd
// session bus path. Escape every byte not safe in a D-Bus address.
fn session_address() -> Option<OsString> {
    if let Some(address) = std::env::var_os("DBUS_SESSION_BUS_ADDRESS") {
        if !address.is_empty() {
            return Some(address);
        }
    }
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    if !runtime.is_absolute() {
        return None;
    }
    let bus = runtime.join("bus");
    let mut address = String::from("unix:path=");
    for byte in bus.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-' | b'.') {
            address.push(char::from(*byte));
        } else {
            use std::fmt::Write;
            write!(&mut address, "%{byte:02X}").ok()?;
        }
    }
    Some(address.into())
}

fn lookup(
    executable: &Path,
    address: &OsStr,
    provider: &str,
    deadline: Duration,
    extra_env: &[(&str, &OsStr)],
) -> Result<Option<String>, Failure> {
    if !matches!(provider, "commandcode" | "opencode-go" | "openai-credit") {
        return Err(Failure::Unavailable);
    }
    let mut command = Command::new(executable);
    // The command line contains only program text and public selectors. Do not
    // inherit G_DBUS_DEBUG or Python/loader variables: they can expose secrets.
    command
        .args(["-I", "-c", HELPER, provider])
        .env_clear()
        .env("DBUS_SESSION_BUS_ADDRESS", address)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let mut child = command.spawn().map_err(|_| Failure::Unavailable)?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Failure::Unavailable);
    };
    let (tx, rx) = mpsc::sync_channel(1);
    let reader = std::thread::Builder::new().spawn(move || {
        let mut bytes = Zeroizing::new(Vec::new());
        let result = stdout
            .take((MAX_OUTPUT + 1) as u64)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = tx.send(result);
    });
    if reader.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Failure::Unavailable);
    }
    let end = Instant::now() + deadline;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::Timeout);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::Unavailable);
            }
        }
    };
    let output = rx
        .recv_timeout(Duration::from_millis(200))
        .map_err(|_| Failure::Unavailable)?
        .map_err(|_| Failure::Unavailable)?;
    if output.len() > MAX_OUTPUT {
        return Err(Failure::Oversize);
    }
    if !status.success() {
        return Err(Failure::from_status(status.code()));
    }
    if output.as_slice() == MISSING {
        return Ok(None);
    }
    let value = output.strip_prefix(FOUND).ok_or(Failure::Unavailable)?;
    if value.len() > MAX_SECRET {
        return Err(Failure::Oversize);
    }
    let text = std::str::from_utf8(value).map_err(|_| Failure::Invalid)?;
    if text.trim().is_empty() {
        return Err(Failure::Invalid);
    }
    Ok(Some(text.to_owned()))
}

impl CredentialStore for SecretService {
    fn load(&self, resource: &str) -> Result<Option<String>, ProviderError> {
        let provider = selector(resource).ok_or_else(|| Failure::Unavailable.provider_error())?;
        let address = session_address().ok_or_else(|| Failure::Unavailable.provider_error())?;
        lookup(Path::new("/usr/bin/python3"), &address, provider, DEADLINE, &[])
            .map_err(Failure::provider_error)
    }

    fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> {
        Err(Failure::Unavailable.provider_error())
    }

    fn delete(&self, _: &str) -> Result<(), ProviderError> {
        Err(Failure::Unavailable.provider_error())
    }
}

#[cfg(test)]
#[path = "secret_tests.rs"]
mod tests;

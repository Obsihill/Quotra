//! Win32 system-message bridge for Quotra's UI.
//!
//! On Windows, construct [`SystemMessageSink`] on the UI thread, keep it alive,
//! and continue pumping that thread's normal Win32/WinUI dispatcher. Events are
//! sent through a standard channel; a receiver thread can marshal them to WinUI's
//! DispatcherQueue. The sink must be dropped on the creating thread and is
//! intentionally neither `Send` nor `Sync`. It never invokes application code
//! inside the window procedure. This crate does not persist settings.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum TrayCommand {
    ToggleWidget = 1,
    ProviderSettings = 2,
    Exit = 3,
    ToggleRunAtStartup = 4,
    ClaudeStatus = 5,
}

impl TryFrom<u32> for TrayCommand {
    type Error = ();
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::ToggleWidget),
            2 => Ok(Self::ProviderSettings),
            3 => Ok(Self::Exit),
            4 => Ok(Self::ToggleRunAtStartup),
            5 => Ok(Self::ClaudeStatus),
            _ => Err(()),
        }
    }
}

/// Errors from Shell_NotifyIcon do not always set a Win32 last-error code.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Win32Failure {
    pub operation: &'static str,
    pub code: Option<u32>,
}

impl std::fmt::Display for Win32Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.code {
            Some(code) => write!(f, "{} failed (Win32 error {code})", self.operation),
            None => write!(f, "{} failed (no Win32 error available)", self.operation),
        }
    }
}
impl std::error::Error for Win32Failure {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ShellEvent {
    ToggleRequested,
    SystemThemeChanged,
    DisplayChanged,
    TrayCommandRequested(TrayCommand),
    /// Explorer accepted the icon, including after a TaskbarCreated broadcast.
    TrayIconAdded,
    TrayIconFailed(Win32Failure),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RegistrationStatus {
    Disabled,
    Active,
    Failed(Win32Failure),
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{ShellOptions, SystemMessageSink};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_command_values_are_compatible_with_original() {
        assert_eq!(TrayCommand::try_from(1), Ok(TrayCommand::ToggleWidget));
        assert_eq!(TrayCommand::try_from(2), Ok(TrayCommand::ProviderSettings));
        assert_eq!(TrayCommand::try_from(3), Ok(TrayCommand::Exit));
        assert_eq!(
            TrayCommand::try_from(4),
            Ok(TrayCommand::ToggleRunAtStartup)
        );
        assert_eq!(TrayCommand::try_from(0), Err(()));
        assert_eq!(TrayCommand::try_from(5), Ok(TrayCommand::ClaudeStatus));
        assert_eq!(TrayCommand::try_from(6), Err(()));
    }
}

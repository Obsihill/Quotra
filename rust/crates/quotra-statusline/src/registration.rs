use super::*;
use quotra_claude::oauth::parse_credential_value;

#[derive(Debug, PartialEq, Eq)]
pub enum Registration {
    Ready,
    NoLogin,
    Custom,
    Disabled,
}

/// Use the same command for registration and uninstall. Claude Code runs it
/// through either Git Bash or PowerShell on Windows.
pub fn bundled_bridge(home: &Path, app: &Path) -> Result<Bridge, Error> {
    let script = app.join("claude-statusline.ps1");
    let helper = app.join("quotra-statusline-cli.exe");
    if !app.is_absolute()
        || ![&script, &helper]
            .iter()
            .all(|p| fs::symlink_metadata(p).is_ok_and(|m| regular(&m)))
    {
        return Err(Error::Io);
    }
    let script = script.to_str().ok_or(Error::UnsafePath)?.replace('\\', "/");
    if script.contains(['"', '$', '\u{60}', '\n', '\r', '\0']) {
        return Err(Error::UnsafePath);
    }
    Bridge::new(
        home,
        format!(
        "powershell -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File \"{script}\""
    ),
    )
}

const MARKER: &str = "auto-statusline.txt";

impl Bridge {
    /// Only configure a signed-in Claude Code profile and never take over an
    /// existing command. A marker persists the user's decision to remove it.
    pub fn register_if_signed_in(&self) -> Result<Registration, Error> {
        ensure_dirs(&self.home, false)?;
        let Some(file) = read_checked(&self.home.join(".credentials.json"), MAX_CREDENTIAL_BYTES)?
        else {
            return Ok(Registration::NoLogin);
        };
        let root: Value = serde_json::from_slice(&file.bytes).map_err(|_| Error::InvalidInput)?;
        if parse_credential_value(&root).is_err() {
            return Ok(Registration::NoLogin);
        }
        let settings = load_settings(&self.home.join("settings.json"))?.0;
        if settings["disableAllHooks"] == true {
            return Ok(Registration::Disabled);
        }
        if managed(&settings, &self.command) {
            return Ok(Registration::Ready);
        }
        if !settings["statusLine"].is_null() {
            return Ok(Registration::Custom);
        }
        let dir = self.home.join("quotra");
        ensure_dirs(&dir, true)?;
        let marker = dir.join(MARKER);
        if read_checked(&marker, MAX_BINDING_BYTES)?.is_some() {
            return Ok(Registration::Disabled);
        }
        let temp = Temp::write(
            &dir,
            "auto-",
            fingerprint(self.command.as_bytes()).as_bytes(),
        )?;
        if !matches_original(
            &self.home.join(".credentials.json"),
            Some(&file),
            MAX_CREDENTIAL_BYTES,
        )? {
            return Err(Error::Changed);
        }
        if self.install()? == Change::Updated {
            replace_sample(&temp.path, &marker)?;
        }
        Ok(Registration::Ready)
    }

    /// Never remove a manually installed or subsequently replaced command.
    pub fn remove_auto(&self) -> Result<Change, Error> {
        ensure_dirs(&self.home, false)?;
        if !self.home.is_dir() {
            return Ok(Change::Unchanged);
        }
        let dir = self.home.join("quotra");
        ensure_dirs(&dir, false)?;
        let marker = dir.join(MARKER);
        let Some(owner) = read_checked(&marker, MAX_BINDING_BYTES)? else {
            return Ok(Change::Unchanged);
        };
        if owner.bytes != fingerprint(self.command.as_bytes()).as_bytes() || !self.is_installed()? {
            return Ok(Change::Unchanged);
        }
        let change = self.remove()?;
        if change == Change::Updated && matches_original(&marker, Some(&owner), MAX_BINDING_BYTES)?
        {
            fs::remove_file(marker).map_err(|_| Error::Io)?;
        }
        Ok(change)
    }
}

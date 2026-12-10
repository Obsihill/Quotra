//! Settings persistence only. Usage history has no verified account provenance.
use quotra_app_services::{history::HistoryStore, settings::{SettingsDocument, SettingsStore}};
use std::{io, path::PathBuf, sync::Arc};

/// Runtime histories never share a namespace with any pre-existing disk file.
pub fn fresh_history() -> Arc<quotra_core::UsageHistory> {
    Arc::new(quotra_core::UsageHistory::new())
}

pub struct Persistence {
    pub settings: SettingsDocument,
    settings_store: SettingsStore,
}

impl Persistence {
    pub fn default_stores() -> io::Result<(SettingsStore, HistoryStore)> {
        let root = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is not set"))?;
        let base = PathBuf::from(root).join("QuotraRust");
        Ok((SettingsStore::new(base.join("winui-settings.json")), HistoryStore::new(base.join("usage-history.json"))))
    }
    // Do not even read, create, migrate, or overwrite the legacy history file.
    pub fn load(settings_store: SettingsStore, _history_store: HistoryStore) -> io::Result<Self> {
        let settings = settings_store.load()?;
        Ok(Self { settings, settings_store })
    }
    pub fn save_settings(&self) -> io::Result<()> {
        // Unknown fields may contain untrusted text; never copy them into a
        // newly written file. Read-only settings still allow the widget to run.
        if !self.settings.extra.is_empty() {
            return Err(io::Error::other("unknown settings properties; file not changed"));
        }
        self.settings_store.save(&self.settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_path_is_not_needed_for_settings_or_runtime() {
        let dir = PathBuf::from(std::env::var_os("TMPDIR").unwrap()).join(format!("quotra-widget-test-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ss = SettingsStore::new(dir.join("settings.json"));
        // A directory cannot be read as a history file, and is never opened here.
        let hs = HistoryStore::new(dir.clone());
        let mut p = Persistence::load(ss.clone(), hs.clone()).unwrap();
        p.settings.settings.pinned = false;
        p.save_settings().unwrap();
        let runtime = fresh_history();
        assert_eq!(runtime.total_samples(), 0);
        assert!(runtime.points("commandcode-monthly-0123456789ABCDEF-individual-pro", quotra_core::UsageWindow::Primary).is_empty());
        drop(p);
        let loaded = Persistence::load(ss, hs.clone()).unwrap();
        assert!(!loaded.settings.settings.pinned);
        loaded.save_settings().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn unknown_settings_are_not_overwritten() {
        let dir = PathBuf::from(std::env::var_os("TMPDIR").unwrap()).join(format!("quotra-settings-test-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let contents = b"{\"unexpectedCredential\":\"synthetic-secret\"}";
        std::fs::write(&path, contents).unwrap();
        let mut p = Persistence::load(SettingsStore::new(path.clone()), HistoryStore::new(dir.join("history.json"))).unwrap();
        p.settings.settings.pinned = true;
        assert!(p.save_settings().is_err());
        assert_eq!(std::fs::read(path).unwrap(), contents);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

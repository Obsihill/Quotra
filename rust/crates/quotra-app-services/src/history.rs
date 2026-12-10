use crate::{atomic, UsageHistory};
use std::{
    io,
    path::{Path, PathBuf},
};

/// Persistence for the same UsageHistory consumed by quotra-app-core's sampler.
#[derive(Debug, Clone)]
pub struct HistoryStore {
    path: PathBuf,
}
impl HistoryStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// Missing files load as empty; errors are surfaced, so the caller chooses
    /// whether to warn and run with an in-memory history without overwriting it.
    pub fn load(&self) -> io::Result<UsageHistory> {
        let (history, warning) = UsageHistory::load(&self.path);
        match warning {
            Some(w) => Err(io::Error::new(io::ErrorKind::InvalidData, w)),
            None => Ok(history),
        }
    }
    pub fn save(&self, history: &UsageHistory) -> io::Result<()> {
        atomic::replace_with(&self.path, |stage| match history.save(stage) {
            Some(message) => Err(io::Error::other(message)),
            None => Ok(()),
        })
    }
}

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A unique sibling directory is claimed atomically. The staged payload and the
/// target are on the same filesystem. A crash may leave the directory behind.
struct Staging(PathBuf);
impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn replace_with(
    path: &Path,
    write: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    if path.file_name().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target must be a file path",
        ));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut staging = None;
    for _ in 0..100 {
        let name = format!(
            ".quotra-{}-{}-{}",
            std::process::id(),
            stamp,
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let dir = parent.join(name);
        match fs::create_dir(&dir) {
            Ok(()) => {
                staging = Some(Staging(dir));
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    let staging = staging.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot reserve staging directory",
        )
    })?;
    let staged = staging.0.join("payload");
    write(&staged)?;
    // FlushFileBuffers on Windows requires a handle opened for writing.
    fs::OpenOptions::new()
        .write(true)
        .open(&staged)?
        .sync_all()?;
    // std::fs::rename replaces an existing file, including on Windows. It can
    // fail (e.g. sharing violations); never delete the destination as fallback.
    fs::rename(&staged, path)?;
    // Sync the directory on Unix where opening it is supported. Failure here
    // occurs after replacement, so it is intentionally best-effort.
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

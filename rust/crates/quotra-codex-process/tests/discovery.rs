use quotra_codex_process::{discover, Discovery, Package};
use std::{
    fs, io,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::var_os("TMPDIR").map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("quotra-codex-discovery-tests")
            .join(format!(
                "{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn file(&self, path: &str) -> PathBuf {
        let p = self.0.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, b"fixture, not executable").unwrap();
        p
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn fail() -> io::Result<Vec<Package>> {
    Err(io::Error::new(io::ErrorKind::PermissionDenied, "injected"))
}
#[test]
fn bundle_before_path_and_package_and_lazy_package_query() {
    let s = Scratch::new();
    let bundle = s.file("local/OpenAI/Codex/bin/version A/codex.exe");
    s.file("path/codex.exe");
    let d = Discovery {
        local_roots: vec![s.0.join("local")],
        path_entries: vec![s.0.join("path")],
    };
    assert_eq!(discover(&d, &fail).unwrap(), Some(bundle));
}
#[test]
fn newest_bundle_wins_even_with_spaces_and_multiple_roots() {
    let s = Scratch::new();
    let old = s.file("one/OpenAI/Codex/bin/old/codex.exe");
    std::thread::sleep(std::time::Duration::from_millis(30));
    let new = s.file("one/OpenAI/Codex/bin/new/codex.exe");
    s.file("two/OpenAI/Codex/bin/newest/codex.exe");
    assert!(
        fs::metadata(old).unwrap().modified().unwrap()
            < fs::metadata(&new).unwrap().modified().unwrap()
    );
    let d = Discovery {
        local_roots: vec![s.0.join("one"), s.0.join("two")],
        path_entries: vec![],
    };
    assert_eq!(discover(&d, &fail).unwrap(), Some(new));
}
#[test]
fn quoted_path_and_alias_skipping() {
    let s = Scratch::new();
    s.file("Microsoft/WindowsApps/codex.exe");
    let expected = s.file("a spaced path/codex.exe");
    let alias = format!("\"{}\"", s.0.join("Microsoft/WindowsApps").display());
    let d = Discovery {
        local_roots: vec![],
        path_entries: vec![
            alias.into(),
            format!("\"{}\"", s.0.join("a spaced path").display()).into(),
        ],
    };
    assert_eq!(discover(&d, &fail).unwrap(), Some(expected));
}
#[test]
fn package_candidates_filter_and_errors() {
    let s = Scratch::new();
    s.file("unrelated/app/resources/codex.exe");
    let expected = s.file("package/app/resources/bin/codex.exe");
    s.file("package/bin/codex.exe");
    let packages = || {
        Ok(vec![
            Package {
                name: "other".into(),
                location: s.0.join("unrelated"),
            },
            Package {
                name: "OpenAI.CoDeX".into(),
                location: s.0.join("package"),
            },
        ])
    };
    assert_eq!(
        discover(&Discovery::default(), &packages).unwrap(),
        Some(expected)
    );
    assert_eq!(
        discover(&Discovery::default(), &fail).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(discover(&Discovery::default(), &|| Ok(vec![]))
        .unwrap()
        .is_none());
}
#[test]
fn all_package_layouts_are_considered() {
    let s = Scratch::new();
    for (i, relative) in [
        "app/resources/codex.exe",
        "resources/codex.exe",
        "app/resources/bin/codex.exe",
        "bin/codex.exe",
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("package-{i}");
        let expected = s.file(&format!("{name}/{relative}"));
        let pkg = || {
            Ok(vec![Package {
                name: "Codex".into(),
                location: s.0.join(&name),
            }])
        };
        assert_eq!(
            discover(&Discovery::default(), &pkg).unwrap(),
            Some(expected)
        );
    }
}
#[cfg(windows)]
#[test]
fn quoted_path_preserves_non_unicode_windows_names() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    let s = Scratch::new();
    let dirname = OsString::from_wide(&[b'x' as u16, 0xD800, b'y' as u16]);
    let path = s.0.join(dirname);
    fs::create_dir_all(&path).unwrap();
    let expected = path.join("codex.exe");
    fs::write(&expected, b"synthetic").unwrap();
    let mut quoted = OsString::from("\"");
    quoted.push(&path);
    quoted.push("\"");
    let d = Discovery {
        local_roots: vec![],
        path_entries: vec![quoted.into()],
    };
    assert_eq!(discover(&d, &fail).unwrap(), Some(expected));
}
#[test]
fn malformed_bundle_path_is_error_not_missing() {
    let d = Discovery {
        local_roots: vec![PathBuf::from("bad\0path")],
        path_entries: vec![],
    };
    assert!(discover(&d, &|| Ok(vec![])).is_err());
}

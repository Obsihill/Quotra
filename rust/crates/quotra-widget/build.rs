use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=assets/Quotra.ico");
    println!("cargo:rerun-if-changed=widget.rc");
    println!("cargo:rerun-if-env-changed=RC");
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("widget.res");
    let compiler = env::var_os("RC")
        .map(PathBuf::from)
        .or_else(sdk_compiler)
        .unwrap_or_else(|| "rc.exe".into());
    let status = Command::new(compiler)
        .args(["/nologo", "/fo"])
        .arg(&output)
        .arg("widget.rc")
        .status()
        .expect("Install the Windows SDK or set RC to the path of rc.exe");
    assert!(status.success(), "Could not compile the Quotra icon");
    println!("cargo:rustc-link-arg-bin=quotra-widget={}", output.display());
}

// Cargo can run outside a Visual Studio developer shell.
fn sdk_compiler() -> Option<PathBuf> {
    let bin = PathBuf::from(env::var_os("ProgramFiles(x86)")?).join(r"Windows Kits\10\bin");
    fs::read_dir(bin)
        .ok()?
        .flatten()
        .map(|entry| entry.path().join(r"x64\rc.exe"))
        .filter(|path| path.is_file())
        .max()
}

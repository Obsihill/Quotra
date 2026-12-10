# Experimental widget: offline build and diagnostic staging

This creates a **diagnostic**, not a release or installer. It does not sign, deploy, install a runtime, or modify the application, its source tree, the system startup registration, credentials, or settings. The only launch is `--smoke-test`. Re-review that mode's source before using this tool after widget changes: it is an experimental code path, not a security boundary.

## Prerequisites and exact commands

Windows x64, Python 3, Rust/Cargo with `x86_64-pc-windows-msvc`, a working MSVC linker and Windows SDK, cached Cargo dependencies, and a usable Windows App SDK framework package are required. No network fetch is attempted by Cargo (`--offline`); that flag is **not** a network sandbox for arbitrary build scripts or applications. Use a trusted source tree and cached crates. The script copies the Rust crates and embedded provider catalog into a new scratch snapshot; it does not write the checkout or its lockfile. Do not run two workers editing sources during snapshot creation if a coherent reproducible snapshot matters.

In **PowerShell**, from the repository root:

```powershell
python .\rust\tools\release\stage.py --name quotra-widget-example
```

`--name` must be a new single directory name; omit it for a timestamp/PID name. The output is under `%LOCALAPPDATA%\hermes\cache\scratch\<name>`. The script fails rather than silently changing an out-of-date lockfile. If the checkout's lockfile is stale, you can **explicitly** resolve from the existing local cache in the scratch snapshot only:

```powershell
python .\rust\tools\release\stage.py --name quotra-widget-resolved --refresh-snapshot-lock
```

Offline resolution can select different versions than the original lockfile and depends on the cache; preserve the resulting `stage\Cargo.lock` and `snapshot` to make the inputs auditable. To reuse a preserved lockfile without touching the checkout:

```powershell
python .\rust\tools\release\stage.py --name quotra-widget-rebuild --lockfile "$env:LOCALAPPDATA\hermes\cache\scratch\quotra-widget-resolved\stage\Cargo.lock"
```

The script runs the following commands (with `$manifest` set to the scratch snapshot's `rust\crates\quotra-widget\Cargo.toml` and `CARGO_TARGET_DIR` set to the scratch target directory):

```powershell
cargo tree --offline --locked --manifest-path $manifest --target x86_64-pc-windows-msvc -e features
cargo build --release --offline --locked --manifest-path $manifest --target x86_64-pc-windows-msvc --bin quotra-widget
```

It records the toolchain, snapshot file hashes, both input/build lock hashes, executable and icon hashes, and PE imports. A preserved snapshot, lockfile, matching Cargo/rustc/MSVC/SDK, cached dependencies, environment and target are needed to repeat a build. There is **no bit-for-bit reproducibility claim**: two builds of an earlier snapshot in different directories produced different EXE hashes, and local toolchains/configuration can differ. A concurrent source edit can produce a mixed snapshot; hashes document the files actually copied.

The script copies the actual release EXE and the icon into `stage`, then launches the staged executable with exactly `--smoke-test` and `stage` as its working directory. It then makes a ZIP of just those two payload files, extracts them to a different scratch directory, checks the extracted SHA-256 hashes against the staged files, and launches the relocated EXE with `--smoke-test` from a third, empty working directory. Both invocations must exit successfully within 60 seconds and emit the success marker; otherwise the diagnostic fails. `diagnostic.json` records the relocation paths, hashes and second smoke result, and `relocated-smoke.log` records its output. The original stage and snapshot still exist during this check, so it is not proof that all possible fallback paths are absent.

Each child receives a small allowlist of Windows environment variables rather than inherited provider/API tokens; home, app-data, temp and PATH are redirected. This is useful isolation, **not a Windows sandbox**: Windows/WinRT/graphics APIs and the installed package graph remain available; changing environment variables does not redirect every Windows known-folder or system access. The widget smoke path uses synthetic sources and a hidden UI, not `--app`, `--live`, `--desktop-shell`, startup commands, a real tray/hotkey, real provider stores or production services. It does not load the icon or prove absence of all OS-internal registry access. Driver cache files may be created inside the isolated home. The relocation check only proves this hidden smoke passed at another path with a different working directory on this machine; it does not test tray registration, installation, or a clean machine.

Outputs:

* `stage\quotra-widget.exe`, `stage\assets\Quotra.ico`, `stage\Cargo.lock`;
* `stage\diagnostic.json`, `stage\cargo-features.log`, compiler/Cargo version logs, `build.log`, `smoke.log` and `relocated-smoke.log`; `lock.log` is included when lock resolution was requested;
* `diagnostic.zip`, a diagnostic copy of those stage files, including on a handled failure; `snapshot`, build intermediates, isolated home and caches are not included.
* `relocation-payload.zip`, `relocated-payload` and `relocation-working-directory` in the scratch root (not included in `diagnostic.zip`). The payload ZIP is a test input, not an installer or independently verified distribution artifact.

Logs, the executable, file list and JSON disclose absolute user/build paths. Inspect/redact before sharing. The source snapshot and build outputs are retained in scratch and may be pruned by Hermes; this tool never removes them. The archive is not a distribution-ready app. A sampled module list is best effort, not a complete list of dynamic loads or transitive dependencies. A direct-import list is not a self-contained-runtime proof.

## Offline staging tests

On Windows, from the repository root:

```powershell
python -m unittest discover -s .\rust\tools\release -p test_stage.py -v
```

These tests create temporary synthetic inputs under the Hermes scratch directory and run the real staging orchestration with compiler, PE inspection and widget execution mocked. They exercise the two launch plans, ZIP round-trip and checksums, isolated environment, archive output, timeout handling, failures and scratch-only lock regeneration. They do not build or launch Quotra, require a real runtime, perform installer checks or demonstrate actual widget portability. Windows-only integration cases are skipped on other OSes.

For comparison, the original `tools/publish-release.ps1` publishes the .NET app with `--self-contained true`, and `packaging/windows/Quotra.iss` installs it per-user with shortcuts and uninstall behavior; `tools/verify-installer.ps1` exercises installation, upgrade, tray startup and uninstall on an isolated CI runner. This Rust diagnostic intentionally does none of those installer operations and does not inherit their guarantees.

## Verified run on this machine

The run `quotra-release-isolated-final-20261210` built on `x86_64-pc-windows-msvc` with Rust/Cargo 1.100.1 and ran from its staged working directory. `--smoke-test` exited 0, confirmed a hidden UI, four synthetic provider labels/samples, synthetic shell events, and disabled hotkey/tray. It was not a visual, functional live-account, settings, registry, or real tray test. The staged EXE was 5,879,808 bytes, SHA-256 `039bdacb70cf4649b10c6aa077743167a209997cab85f41f9ae7e7aca3911205`; its lockfile SHA-256 was `edd98768c8b6de0f708e93fe76867bd5a0d9c756346beeb6938e69921efc8cf9`. `diagnostic.zip` was checked for integrity. The initial separate locked snapshot failed because its checkout lockfile was stale at that time. An offline-generated scratch lockfile built successfully; a later source snapshot had the same lock hash as the generated one. No source lockfile was edited by this tool.

The PE machine is `0x8664` (x64). Direct imports, as independently confirmed by MSVC `dumpbin /DEPENDENTS`, are:

```text
kernel32.dll, secur32.dll, crypt32.dll, advapi32.dll, user32.dll,
api-ms-win-core-synch-l1-2-0.dll, combase.dll,
api-ms-win-shcore-scaling-l1-1-1.dll, shell32.dll, dwmapi.dll,
ws2_32.dll, ntdll.dll, api-ms-win-core-winrt-l1-1-0.dll,
ole32.dll, oleaut32.dll, comctl32.dll, d2d1.dll, dwrite.dll,
d3d11.dll, bcryptprimitives.dll, bcrypt.dll, VCRUNTIME140.dll,
api-ms-win-crt-math-l1-1-0.dll, api-ms-win-crt-string-l1-1-0.dll,
api-ms-win-crt-runtime-l1-1-0.dll, api-ms-win-crt-stdio-l1-1-0.dll,
api-ms-win-crt-locale-l1-1-0.dll, api-ms-win-crt-heap-l1-1-0.dll
```

The EXE also contains separate import descriptors for uppercase `ADVAPI32.dll`, `KERNEL32.dll` and `WS2_32.dll`; the PE diagnostic found no delay-import descriptors. `VCRUNTIME140.dll` and `ucrtbase.dll` were observed from Windows `System32`; the VC/UCRT runtime is an external prerequisite, not staged.

`naui`, `naui-windows` and `naui-winui3` 0.20.1 were built without the `self-contained` feature. Their dynamic bootstrap selects an installed Windows App SDK framework (versions 2, CBS.2, 1.8, CBS.1.8, 1.7, 1.6, CBS.1.6, 1.5, 1.4, 1.3, CBS, in that order). In this run, sampled modules were loaded from `C:\Program Files\WindowsApps\Microsoft.WindowsAppRuntime.2_2.7.0.0_x64__8wekyb3d8bbwe`, including `Microsoft.UI.Xaml.dll`, `Microsoft.UI.Xaml.Controls.dll`, `Microsoft.UI.Windowing.dll`, `Microsoft.UI.Input.dll`, `CoreMessagingXP.dll`, and other runtime DLLs listed in `diagnostic.json`. The runtime is **not included** in the stage. A machine lacking a usable matching framework/runtime may fail startup; no clean-machine or alternate-Windows-version test was performed. Source catalog `src\Quotra.WinUI\Data\providers.json` is compiled with `include_str!`, not required next to the EXE.

## Relocation and icon

The earlier `quotra-release-isolated-final-20261210` snapshot hardcoded an icon path under its build tree. The widget has since been changed to resolve `assets\Quotra.ico` beside the current executable. Cargo does not automatically copy this asset; this staging script does. Isolated widget tests cover relocation and loading a copied icon, plus missing and corrupt icons; they do not register a tray.

A subsequent `quotra-release-tray-20261210022356` staged build passed hidden smoke and the ZIP integrity check, with `assets/Quotra.ico` included. The smoke has tray and hotkey disabled and does **not** load the icon, so neither this result nor the relocation tests prove actual tray registration, Explorer recovery or clean-machine behavior. The previous diagnostic's field named `compiled_source_icon_path` describes a snapshot path, not evidence of a current compiled path. New diagnostics use `snapshot_source_icon_path` instead; UTF-8 binary-string checks alone cannot prove a path is absent in other encodings. The build still depends on installed Windows App Runtime and VC runtime; recheck on a clean supported target before claiming portability.

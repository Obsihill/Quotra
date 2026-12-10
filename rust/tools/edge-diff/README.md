# Edge gesture differential check

Offline, synthetic comparison between the pinned C# `EdgeWatcher.Consider` and the actual Rust `quotra-platform/src/edge.rs` gesture state machine. The C# source is read from Git commit `814159d5bcfa8dcd9de1b0733b8f501fb5d5dc68` and checked against the working copy (allowing CRLF differences). Only `DateTimeOffset.Now` is replaced with a deterministic test clock; UI, monitor, dispatcher and native APIs are stubbed. The Rust driver imports the actual edge source and uses the same synthetic operations.

Run on a machine with the pinned Git object, .NET 10 SDK/runtime, Rust and Python installed:

```powershell
$env:TMPDIR = "$env:LOCALAPPDATA\hermes\cache\scratch"
python .\rust\tools\edge-diff\compare.py
```

Build files are created and removed in `TMPDIR`; the script disables .NET's development-certificate generation, telemetry, global-tools PATH changes, workload update notifications and SDK vulnerability metadata refresh. NuGet sources are cleared. The inputs are deterministic (seed 14205), 103,500 rearm/sample operations with various top coordinates, boundary movements and timing, and at least 500 expected triggers. Mismatches, sample count or too few triggered fixtures cause a nonzero exit.

This compares the pure gesture decision for those synthetic traces only. It does not open a window, inspect a pointer, connect to services or prove Win32 hook, DPI, real-monitor geometry, scheduling or visual behavior.

**Earlier first-run side effect:** before certificate generation was disabled, the .NET CLI displayed a message saying it had installed an ASP.NET Core HTTPS development certificate. Whether the Windows certificate store actually changed or the certificate was already present was not checked; do not delete certificates based on this log alone.

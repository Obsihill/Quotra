# quotra-providers

Standalone synchronous Rust library for the Codex, Command Code and OpenCode Go usage providers. No dependency on the UI or core crate. All tests use synthetic credentials, HTTP mocks or a synthetic child executable; no production requests or real credential reads.

## Public API

- `ProviderSnapshot`, `WindowUsage` distinguish unknown usage/reset (`None`) from zero. `ProviderError` has secret-free messages.
- `http::HttpTransport` performs blocking GETs with per-request timeouts and redirects disabled. Inject a `Transport` for tests. Codex/Command Code non-default hosts are restricted to loopback HTTP(S); OpenCode's endpoint is pinned. Errors never include request/response contents. Treat `codex::FetchResult::raw_json` as sensitive: the original stores successful/schema-error response bodies for diagnostics and consumers must redact before display/logging.
- `auth::{CredentialStore, WindowsVault}` provides explicit load/save/delete against the original Windows PasswordVault resource names. No environment-key or plaintext fallback. Calls are opt-in; saving or deleting changes the user's Windows vault. Non-Windows returns an error.
- `codex::{parse,parse_raw,Credential,auth_path,fetch_http,fetch_app_server,find_executable,select_bucket,fetch}`: recursive aliases, elapsed/reset windows, session-only snapshot, CLI JSON-RPC first and read-only `auth.json` HTTP fallback. `parse` accepts a caller-supplied UTC clock. `fetch_http` and `fetch` use an injected HTTP transport. Never refreshes tokens itself.
- `command_code::{normalize_key,plan_info,parse_usage,fetch_with_key,fetch_saved}`: resolves organization, fetches credits/subscription, computes known monthly plan and five-hour windows, hashes account identifier for history. Explicit-key verification does not touch vault.
- `opencode::{parse_window,parse_usage,fetch_with_key,fetch_saved}`: monthly usage and reset handling. Explicit-key verification does not touch vault.

`cargo test --features fixture` additionally builds an entirely synthetic child app-server for exercising the JSON-RPC handshake. `cargo test` works without that fixture binary.

## Command Code reset regression oracle

`tests/command-code-oracle` links the actual C# provider parser from pinned commit `814159d5bcfa8dcd9de1b0733b8f501fb5d5dc68`, supplies only synthetic JSON and invokes `ParseUsage` via reflection. Its credential and self-test stubs throw, and it makes no HTTP calls. It checks both app-facing snapshot windows for 11 timestamp cases; the Rust mock-transport regression checks the same cases through `fetch_with_key`. This is not a general parser-parity test. With .NET 10 SDK and `TMPDIR` pointing to a scratch directory, from the oracle directory (bash):

```sh
export ORACLE="$TMPDIR/quotra-command-oracle-repro" DOTNET_GENERATE_ASPNET_CERTIFICATE=false DOTNET_ADD_GLOBAL_TOOLS_TO_PATH=false DOTNET_CLI_TELEMETRY_OPTOUT=true DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE=true DOTNET_NOLOGO=true DOTNET_MULTILEVEL_LOOKUP=0
export DOTNET_CLI_HOME="$ORACLE/home" NUGET_PACKAGES="$ORACLE/packages" TEMP="$ORACLE/tmp" TMP="$ORACLE/tmp"
mkdir -p "$TEMP" "$DOTNET_CLI_HOME"
dotnet restore Oracle.csproj --configfile NuGet.Config -p:BaseIntermediateOutputPath="$ORACLE/obj/" -p:MSBuildProjectExtensionsPath="$ORACLE/obj/" -p:BaseOutputPath="$ORACLE/bin/"
dotnet run --project Oracle.csproj --no-restore -p:BaseIntermediateOutputPath="$ORACLE/obj/" -p:MSBuildProjectExtensionsPath="$ORACLE/obj/" -p:BaseOutputPath="$ORACLE/bin/"
```

## OpenCode Go reset regression oracle

`tests/opencode-reset-oracle` links `OpenCodeUsageSource.cs` and `IUsageSource.cs` from the original commit `814159d5bcfa8dcd9de1b0733b8f501fb5d5dc68`. Before running, verify those working-tree files still match that commit from the repository root:

```sh
git diff --exit-code 814159d5bcfa8dcd9de1b0733b8f501fb5d5dc68 -- src/Quotra.WinUI/Services/OpenCodeUsageSource.cs src/Quotra.WinUI/Services/IUsageSource.cs
```

The oracle invokes the actual C# `ParseWindow` against 25 shared synthetic JSON cases and mirrors the surrounding fetch method's property selection and schema-error mapping without calling the network method. Credential and logging stubs fail closed. `tests/opencode_reset.rs` consumes the same corpus through the Rust `fetch_with_key` with an injected in-memory transport and verifies the snapshot/error. This covers truncation, the seconds/milliseconds cutoff, the .NET year-9999 boundary, invalid/missing resets, duplicate names, escaped names and selected malformed documents. It does not establish full parser, JSON numeric, fetch, UI, identity, credential, or live-service parity. In particular, check other serde_json feature-dependent overrange-number and precision cases separately. Rust now rejects milliseconds above .NET's maximum *after* truncation instead of exposing a year-10000 reset.

From `tests/opencode-reset-oracle` with .NET 10 SDK and `TMPDIR` set to a native scratch path (bash):

```sh
export ORACLE="$TMPDIR/quotra-opencode-oracle" DOTNET_GENERATE_ASPNET_CERTIFICATE=false DOTNET_ADD_GLOBAL_TOOLS_TO_PATH=false DOTNET_CLI_TELEMETRY_OPTOUT=true DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE=true DOTNET_NOLOGO=true DOTNET_MULTILEVEL_LOOKUP=0 DOTNET_SKIP_FIRST_TIME_EXPERIENCE=1
export DOTNET_CLI_HOME="$ORACLE/home" NUGET_PACKAGES="$ORACLE/packages" TEMP="$ORACLE/tmp" TMP="$ORACLE/tmp"
mkdir -p "$TEMP" "$DOTNET_CLI_HOME"
dotnet restore Oracle.csproj --configfile NuGet.Config -p:BaseIntermediateOutputPath="$ORACLE/obj/" -p:MSBuildProjectExtensionsPath="$ORACLE/obj/" -p:BaseOutputPath="$ORACLE/bin/" --disable-build-servers
dotnet run --project Oracle.csproj --no-restore -p:BaseIntermediateOutputPath="$ORACLE/obj/" -p:MSBuildProjectExtensionsPath="$ORACLE/obj/" -p:BaseOutputPath="$ORACLE/bin/" --disable-build-servers
```

From the crate directory, with `CARGO_TARGET_DIR`, `TEMP`, and `TMP` also set to scratch, run `cargo test --offline --locked --test opencode_reset opencode_reset_oracle_corpus_through_injected_fetch -- --exact`. The same corpus has been checked with `--features serde_json/arbitrary_precision`, `--features serde_json/float_roundtrip`, and both features together. Under a restricted safety scope do not substitute a broad test run: other tests exercise paths, subprocesses, or sockets.

## Explicit differences / remaining work

- Blocking API, not async; no cancellation token. Invoke from a worker thread. No UI source registration, UI settings, scheduler, or shared core type integration; consumers translate snapshot types.
- Codex executable discovery searches desktop bundle and PATH but not Windows Store package enumeration. On failure it falls back to the read-only auth file; Store-only/keyring installations can fail.
- `CODEX_HOME` supports process/user/machine fallback, `%VAR%` expansion, `~/`, absolute and profile-relative paths. Its registry fallback and uncommon Windows path normalization are not integration-tested against persisted environment configuration.
- App-server stdout is limited to 4 MiB per line (UTF-8 bytes excluding LF or CRLF), checked during reading. At most eight frames are queued, with one additional producer frame and a fixed-size buffered suffix. If the queue fills, the reader stops and closes stdout rather than waiting for queue space; once queued frames are consumed the RPC sees an ended stream, though an already-queued matching response can win that race. A burst that the old unbounded queue accepted can therefore now fail, and a diagnostic error can be lost if the queue is full. This bounds these buffers, not cumulative traffic, JSON parser allocations or CPU.
- App-server account validation rejects non-object accounts and non-string/non-null `type` values before requesting quota. As in C#, an absent, null or unknown string type is still accepted; this structural check does not verify account identity or prove authentication. The normal HTTP fallback after app-server failure is unchanged.
- App-server discards stderr and attempts to kill/reap the direct child, ignoring cleanup errors; descendants are not killed. The existing detached stdout reader can remain blocked if a descendant retains the pipe. No caller cancellation is exposed. The shared 20-second receive deadline does not bound synchronous spawn, stdin writes, kill, wait, scheduling, or blocked-reader lifetime; it is not a hard deadline. Dropping the receiver cannot interrupt an OS read. This is not the C# cancellation/process-tree behavior. A real transport needs secure pipe creation, lifetime/containment and concurrent cancellable I/O; the standalone `quotra-codex-process` fixture probes are not production transport.
- For safety-restricted verification, run the offline locked fixture tests with the loopback HTTP test skipped and `TEMP`/`TMP`/`CARGO_TARGET_DIR` pointed into Hermes scratch. The skipped test uses a local TCP socket. The synthetic credential HTTP fallback test uses a temporary directory and a mock transport, not a real account file or network.
- No integration test reads/writes the actual Windows PasswordVault: Windows API bindings compile but real vault behavior, replacement semantics, system error mapping and access permissions are not verified. Linux/macOS secret storage is intentionally unsupported.
- Codex usage parsing retains duplicate properties in input order and named lookup uses the last occurrence, even if Cargo unifies serde_json's `arbitrary_precision` feature. Equal-length windows use the first enumerated one. The app-server validates the *whole* frame before selecting its last-property bucket and retains its duplicates. A structural scanner delegates strings and primitive values to serde_json, explicitly applies its default 127-container depth limit, and treats private-looking serde property names as ordinary names (rather than interpreting indistinguishable private map representations). `RawValue` is not used because its nested scan reserves a private-looking name. Full frames, including overwritten properties, are now retained until RPC processing finishes; memory is proportional to the input including duplicates, with the existing 4 MiB frame limit. Direct usage responses still have no input-size or CPU limit. These checks and deterministic mutation tests are not a proof of full JSON compatibility, and the duplicated depth constant must be reviewed when upgrading serde_json.
- Numeric behavior remains dependent on resolved serde_json features: without arbitrary precision, overrange JSON numeric literals can reject the entire document; with it, a non-convertible number can behave like a missing numeric value, allowing an alias. Sentinel-like property names now remain objects, including in RPC frames, rather than being misclassified by serde_json::Value's private representation.
- Codex numeric aliases skip the Rust-only `inf` spelling (including signs/case), as the pinned C# invariant parser does. This is a narrow correction, not complete numeric or parser parity: overrange JSON number literals can reject the whole document, and midpoint rounding in `windows_summary` differs from C#.
- Exact DateTimeOffset.TryParse culture/format compatibility and all extreme numeric timestamp/rounding corner cases are not promised. Normal ISO-8601 timestamps and epoch seconds/milliseconds are supported.
- OpenCode HTTP has its original fixed URL; mock transport can inspect its requests. Actual production networking, remote timeouts and credential-vault interactions are not exercised. Redirect refusal is verified against a synthetic loopback HTTP server.

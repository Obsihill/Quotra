# quotra-claude-source

Standalone adapter from `quotra-claude`'s read-only checked Code OAuth query to `quotra-runtime::UsageSource`. This does not register itself with an application. Explicitly opt in with `ClaudeSource::system()` and add it under the matching enabled catalog ID to a `Coordinator`:

```rust,no_run
use quotra_claude_source::ClaudeSource;
use quotra_runtime::UsageSource;
use std::sync::Arc;

// Construction is inert with respect to credentials and HTTP. Registering and
// running this source WILL read the user's credential and call Anthropic.
let source: Arc<dyn UsageSource> = Arc::new(ClaudeSource::system().unwrap());
# let _ = source;
```

`system()` uses `FileCredentialSource<SystemPaths>` and `HttpsUsageTransport`; see `quotra-claude/README.md` for discovery, filesystem, proxy, HTTPS and secret-handling details. Never use real credentials or production requests for tests. Construct, run and drop the blocking HTTPS client outside async runtimes. To test, `with_adapters(source, transport)` opts in to trusted `CredentialSource` and `UsageTransport` implementations; `with_clock` also injects Unix seconds. The injected clock must be fast, non-panicking and nondecreasing. Adapters receive secrets and must enforce their documented constraints, never log credentials or bodies and be trusted not to panic with sensitive data. Injected components are not sandboxed.

## Semantics and limitations

- `ClaudeSource` uses only `fetch_read_only_checked` and its fixed production endpoint; its default remains OAuth-only: there is **no** refresh, 401 retry, credential write, CLI, statusline or Desktop fallback. An expired/near-expiry token is rejected until another trusted application refreshes it. A missing/401 login or detected account change maps to runtime `NotConnected` (clears values); refresh disabled, missing scope, 403, 429, network, malformed data and other errors map to `Failed` (keeps old values but prevents sampling). Messages are categorical and exclude credentials, paths, HTTP bodies and untrusted headers. Numeric HTTP status and retry timestamp may be displayed.
- Weekly/session windows, reset times, known plan label, Korean labels, note, history key and capture timestamp are copied from the Claude snapshot; session-only usage gets `claude-five-hour`, otherwise `claude`. OAuth snapshots currently have no capture timestamp, so the runtime supplies completion time. Unknown plans map to none. The history keys are **not account-specific**; account switches can mix history unless the application clears/separates it. No verified account identity is obtained or bound. Do not combine with other sources on an assumed identity.
- Each source instance and its clones share one backoff and one in-flight gate. A 429 is retained even when the caller cancels; its Retry-After is based on response receipt and clamped by the Claude library to 60 seconds–24 hours (default 120 seconds). Injected transports must return HTTP 429 as a `UsageResponse`, not as a direct transport error, for this backoff to be recorded. No credential or HTTP operation is attempted while the backoff is active. Independent new source instances do not share backoff. Wall-clock rollback or recreation loses/extends cooldown; a future trusted shared persistent backoff would be needed across instances/restarts.
- Credential reads occur before and, **only after a successful response**, after the request. Expiry is checked against poll-start time, so a sufficiently slow first read can make that decision stale. The file adapter compares path, file identity, complete file hash and credential attributes. Synthetic adapters must supply consistent identities; their parsed credentials have no bound file identity. Checks are not atomic, cannot detect change-and-revert, unverified/reused identities or a change after the last read. Errors, including 401, are not rechecked by the underlying checked query, so a switch while an error is in flight can cause an obsolete error/disconnection to be applied. Arrange trusted account-change observation and call `Coordinator::clear_values`/`set_source` to invalidate revisions, coordinate publication, and re-query; these measures still do not close unobserved or post-check races. The source is not a security boundary for malicious filesystems/adapters.
- Cancellation is polled before start, between credential/transport calls, and by the waiting caller roughly every 20 ms (subject to OS scheduling). The caller returns on cancellation and runtime shutdown need not wait for the detached blocking query. **This does not cancel a blocking file read or HTTP request already in progress**: it may continue using a credential after cancellation; there is a race between each check and operation. The supplied HTTPS transport enforces a 10-second request timeout, but filesystem reads (especially network filesystems) and injected implementations can block forever. One stuck worker retains the source and prevents subsequent polls of the same instance (they fail busy); it is never replaced by another overlapping worker. Recreating sources can create additional stuck workers and bypass that gate/backoff. No strict total execution budget or forced thread termination is provided. Worker panics use Rust's panic hook, so adapters must not put sensitive values in panic payloads.
- The checked query verifies the credential against its source, not a server-authenticated identity. `SystemPaths` may inspect Windows environment registry entries on fetch, not on construction. Read-only file integrity and race limitations in `quotra-claude` still apply.

## The widget's Claude Code lookup

Quotra registers `StatuslineFallbackSource::for_widget` for the current Claude
Code profile or the profile explicitly selected with `--claude-home`. It reads
fresh, credential-bound statusline observations first, then uses the local Code
OAuth login when a fresh observation is unavailable. The collector is bundled in
the Windows installer. The widget registers it for detected Windows logins
with no existing status line. On a temporary lookup failure, a cached sample
can be displayed with its original timestamp until reset, outside forecasting.
Both routes share one process-local generation for the account and organization
UUIDs when available, or the access token. A login change clears the current values, and the next poll can
bind the new login. The widget uses those generations for its in-memory forecast.

## Explicit pinned statusline reader

`StatuslineFallbackSource::new` is the pinned, read-only variant. It uses the caller-selected trusted absolute Claude home for OAuth and for `quotra-statusline::Bridge::read`. The application supplies a collector separately.

```rust,no_run
use quotra_claude_source::StatuslineFallbackSource;
use quotra_runtime::UsageSource;
use std::{path::PathBuf, sync::Arc};
# fn example(explicitly_selected_trusted_home: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
// Only register after the user selects and trusts this home. Fetching WILL use
// its OAuth credentials and contact Anthropic; construction does neither.
let source: Arc<dyn UsageSource> = Arc::new(
    StatuslineFallbackSource::new(explicitly_selected_trusted_home)
        .map_err(|_| "could not construct source")?
);
# let _ = source; Ok(()) }
```

For offline tests `with_transport` accepts a trusted fake and `with_clock` additionally injects nondecreasing Unix seconds. The clock and adapter must be fast, non-panicking, private, and trusted; no injected component is sandboxed. `new` uses the normal HTTPS transport. Independent instances have independent gates and 429 backoffs, and recreating one resets the backoff.

### Fallback behavior

The adapter checks OAuth first and tries a fresh statusline sample after recoverable OAuth failures, including 401, 403, expiry, network failure and 429/backoff. It does **not** perform refresh, profile lookup, identity cache, CLI or Desktop. OAuth completion time is used as before; statusline results keep the collector timestamp. The note identifies statusline fallback but intentionally omits OAuth error details.

### Binding, failure, races and privacy

* The credential file must be present, safely readable and parse as an OAuth credential even if expired or lacking profile scope. A sample's full fingerprint must match that same file; the bridge checks it and rechecks the file. This binds a trusted collector's output to credential **bytes**, not to a server-verified account: it cannot prove that Claude Code or a forged sample actually belongs to that account. Only use homes, ancestors, collectors and samples not writable by adversaries. The selected file is bounded and checked for links/reparse points, content and identity; both an OAuth success and failure are followed by a full file/identity comparison before any fallback. Missing, corrupt, changed or unsafe credentials and bridge I/O failures return `NotConnected`, clearing runtime values. A missing, stale, mismatched, corrupt, oversized or expired sample leaves the original OAuth error unchanged; 401 remains `NotConnected` and ordinary failures remain `Failed`. Cancellation, busy and detected account-change errors never trigger fallback. A fresh sample can be used during 429, without losing the in-memory OAuth backoff.
* The first valid credential file's full-content digest is pinned for the life of this source and its clones. An **observed** changed file (including routine token refresh), a failed credential recheck/read after binding, a detected OAuth account change, or a bridge I/O error permanently revokes that source and its clones: subsequent polls return `NotConnected` without reading credentials or calling OAuth, even if the old file returns. Missing/corrupt credentials before the first binding do not permanently prevent a later first binding. Bridge I/O failures can be transient, but still require a new source. Applications must observe changes promptly, invalidate in-flight revisions with `Coordinator::clear_values`/`set_source`, and explicitly create/register a new source for the newly trusted file. Otherwise old data can remain visible until the next poll, and cancellation or delayed publication can race change handling. A cancelled worker makes a best-effort post-OAuth file check and latches a switch it observes, but cancellation does not guarantee observation. File replacement with identical bytes between polls is not detected. Pre/post checks cannot detect an **unobserved** A→B→A, a replacement after the final check, a server-side account change without a file change, or hostile directory swaps. `Bridge::read` checks the sample while reading but does not perform a final sample-file comparison after its credential check; a concurrently replaced sample can therefore yield an earlier valid observation. Filesystem checks, publication, expiry, and account-change notifications are not atomic. Do not use where these residual races are unacceptable.
* A sample is checked again for age and reset expiry after bridge reading; time can still advance or the sample/credential can change before publication. The runtime does not automatically expire already displayed values: ordinary `Failed` results retain the last values and their original `updated_at` while setting an error. Consumers must use that timestamp and resets to hide or mark stale statusline results; `linked` alone is not freshness. Cancellation returns promptly from the waiting caller but does not stop an in-progress filesystem read or HTTP operation; see the OAuth cancellation caveats above. The outer fallback worker has its own shared in-flight gate and can also remain blocked on filesystem I/O. Never repeatedly recreate stuck sources.
* `quotra-app-core` samples every successful snapshot, even if its history key is absent; it cannot disable sampling per source. To avoid silently joining OAuth and statusline or different accounts, **each accepted observation gets a fresh random ephemeral history key**, including OAuth results in this adapter. Repeated sampling of the same observation uses the same capture timestamp, so the supplied runtime history records at most one point per window and the default forecast remains `Collecting`; no multi-observation forecast is enabled. This is not a general forecast-disable/security API: custom consumers or history injection may behave differently. Each refresh creates new history keys; runtime pruning retains empty keys, so long-running use may grow memory. Do not persist or reuse this history, and arrange bounded lifetime/replacement of the in-memory history externally. Proper account-bound history and a runtime per-source sampling opt-out require changes outside this crate.
* Samples contain quota numbers, capture time and a full credential-file fingerprint; session binding files also contain that fingerprint. Fingerprints, token-derived digests, account usage, OAuth credentials and private statusline input are sensitive. The fallback does not log them but keeps raw credential bytes temporarily and a digest in memory without zeroization; OAuth/bridge and the OS may make further copies. Protect the chosen home and avoid persisting or sharing histories, logs, screenshots or samples. Nothing here validates live-account behavior.

## Offline verification

From this crate directory, with dependencies already cached:

```text
# Set this to an explicitly selected absolute trusted scratch directory.
QUOTRA_TEST_SCRATCH_ROOT='C:/Users/wonji/AppData/Local/hermes/cache/scratch' cargo test --offline --locked
cargo clippy --offline --locked --all-targets --no-deps -- -D warnings
```

Tests require `QUOTRA_TEST_SCRATCH_ROOT`; they create and remove unique synthetic homes under it, with synthetic credentials, samples and settings, plus fake transports/clocks and an in-memory runtime. They cover observed switch→reversion across clones, failed credential and bridge reads, in-flight switches on success/error and cancellation, and initial missing credentials. These do not prove detection of unobserved changes or atomic publication. No test discovers real homes, installs/removes a bridge, calls production/loopback endpoints, inspects the OS registry, opens a window, tray or hotkey, or contacts a package registry. `--offline` requires a populated local Cargo cache.

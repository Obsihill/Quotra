# quotra-provider-sources

Independently buildable, opt-in `quotra-runtime::UsageSource` adapters for the existing synchronous `quotra-providers` implementations. No automatic registration, credential discovery, transport construction, or I/O occurs when constructing a source. The caller supplies the catalog, sources, and runtime coordinator.

## API

- `ProviderSource::codex(http, CodexAuth::{Discover, AuthFile(path)})`: `Discover` opts in to local executable discovery and the default Codex auth-file location. `AuthFile` opts in to reading exactly that file and skips the app-server. The default host is `https://chatgpt.com`.
- `ProviderSource::codex_with_backend(http, host, auth, backend)`: explicit host and injectable `CodexBackend`; `DefaultCodexBackend` delegates to `codex::fetch`. Non-default hosts must be loopback HTTP(S), checked before the backend runs. A custom backend is trusted code and may itself ignore these restrictions.
- `ProviderSource::command_code(http, store)` or `command_code_with_base(http, store, base)`: loads `Quotra.CommandCode` before and after each completed request sequence; a non-default base is constrained by `quotra-providers` to loopback HTTP(S).
- `ProviderSource::opencode_go(http, store)`: loads `Quotra.OpenCodeGo` each fetch; production URL is fixed by `quotra-providers`.
- `SharedTransport` and `SharedStore` are `Arc<dyn ... + Send + Sync>`; inject fakes or explicitly instantiate `quotra_providers::http::HttpTransport` and `quotra_providers::auth::WindowsVault`. This crate never saves or deletes credentials. `WindowsVault` uses account `api-key`; its `Retrieve` errors are treated as missing by the upstream implementation, while other vault errors propagate as generic source failures. On non-Windows, it returns an error. Vault behavior is not integration-tested.
- `with_timeout(Duration)` sets the whole fetch wait (default 45 seconds, maximum 120 seconds, nonzero). `ProviderSource` implements `UsageSource`; register the source in `Coordinator::new` with catalog IDs `codex`, `commandcode`, and `opencode-go`, or install with `set_source`. Clones share the one-in-flight gate. Separate newly constructed sources do not share a gate.

**Forecast safety:** The Command Code history key is a legacy display/sampling
key, not an attested account identity. Do not pass it as `validated_identity`
or persist/merge it as a safe series. A remote plan ID is embedded verbatim and
can contain sensitive text. See [COMMAND_CODE_IDENTITY.md](COMMAND_CODE_IDENTITY.md)
for concrete race, collision, provenance and cross-process counterexamples and
the integration requirements needed to do better.

Example, **only when the caller explicitly wants real access**:

```rust,no_run
use std::sync::Arc;
use quotra_provider_sources::{CodexAuth, ProviderSource};
use quotra_providers::{auth::WindowsVault, http::HttpTransport};
use quotra_runtime::UsageSource;

let http = Arc::new(HttpTransport::new().unwrap());
let store = Arc::new(WindowsVault);
let sources: Vec<(String, Arc<dyn UsageSource>)> = vec![
    ("codex".into(), Arc::new(ProviderSource::codex(http.clone(), CodexAuth::Discover))),
    ("commandcode".into(), Arc::new(ProviderSource::command_code(http.clone(), store.clone()))),
    ("opencode-go".into(), Arc::new(ProviderSource::opencode_go(http, store))),
];
// Pass `sources` and the caller's enabled catalog, history, and clock to Coordinator::new.
```

## Retrieval and state semantics

- Codex normal discovery delegates to upstream: on the default host it tries the local app-server JSON-RPC first, using `account/read` with `refreshToken:false`, rejects an account whose type is explicitly `apiKey` (but does not otherwise strictly validate account type), selects the `codex` bucket or a `rateLimits` object that does not identify a different product, then falls back to **read-only** `auth.json` and two HTTP paths. An auth-file override or non-default host skips app-server; relative override paths resolve against the process working directory. Codex never refreshes the token. The upstream discovery does not enumerate Windows Store packages; keyring/Store-only installations may fail. Snapshot conversion retains original weekly/session selection, labels, limit-reached note, plan, reset time, and history key. The ordinary successful detail is replaced with a fixed redacted message.
- Command Code trims and validates the stored key; resolves identity/org, then requests credits and subscription (three requests at most), reusing upstream plan/window parsing and hashed history key. It compares the last observed credential with the next starting credential and re-reads after the request, even on an HTTP/schema error. A detected switch returns `NotConnected`, clearing previous values without publishing the response; a change noticed at the start consumes one refresh, and the next refresh can fetch the new credential. Missing, whitespace-only or unreadable credentials also clear values. This is a conservative partial check, not identity attestation: it cannot observe changes until a refresh, A→B→A between reads, or a switch after the final read but before publication. The source retains the last observed credential in process memory for exact comparison; it does not log or persist it or guarantee secure erasure. See [COMMAND_CODE_IDENTITY.md](COMMAND_CODE_IDENTITY.md).
- OpenCode trims the stored key and requests monthly usage only. No environment-key or plaintext fallback is added. Key verification/save/delete workflows remain the caller's responsibility; upstream provides explicit-key APIs.
- Missing or whitespace-only OpenCode credentials return a successful empty snapshot, not `NotConnected`: runtime clears previous readings and marks the registered source linked, with an update timestamp. Codex `NoCredential`, rejected/expired credentials, network, rate limit and schema errors are `FetchError::Failed`; keyed HTTP/schema errors and OpenCode store errors are also `Failed`. Runtime consequently retains the previous reading but marks it erroneous and does not sample it. Caller-driven credential changes should use `Coordinator::clear_values` (or replace/remove the source) to invalidate in-flight completions. External changes are not automatically notified to the runtime; removing a source uses runtime's own unlinked transition.
- Provider status and snapshot conversion inherit the upstream parser's known differences; no invented usage is added. Codex failures use generic, secret-free status messages rather than upstream detail/endpoint. Credential-store errors are similarly replaced. Command Code/OpenCode errors are generated by the upstream provider, which discards transport errors and HTTP bodies. `raw_json` from Codex is discarded and is never returned by this adapter.

## Cancellation, timeouts and sensitive data

The runtime-facing `fetch` waits at most its configured timeout and checks cancellation approximately every 25 ms; cancellation returns `Failed`, while Command Code timeout returns `NotConnected` to clear old readings and other timeouts return `Failed`. Late results are discarded. Each in-flight operation runs on a separate thread. Once a wait times out or is cancelled, **the underlying synchronous call is not forcibly stopped**: it can continue to hold credentials, a child process, resources, or execute a network request already started. A gate prevents overlapping retries on the same source/its clones until that worker actually exits; a permanently blocked injected backend/store/transport can permanently occupy that one worker. Creating/replacing sources repeatedly can still accumulate blocked workers. Shutdown joins the runtime-facing worker, not detached underlying workers; this is not a process isolation or hard resource bound.

After cancellation/deadline, the guarded transport refuses new requests and caps each request timeout to the remaining overall time. There is an unavoidable check/start race, an already started request cannot be interrupted by this wrapper, and injected transports may ignore timeouts. Keyed sources also check cancellation after loading the key. The upstream Codex app-server has its own nominal 20-second RPC deadline and kills/reaps its direct child on normal exit, but blocking pipe writes, process startup, filesystem access, descendants, and oversized lines are not completely bounded; it may still read the fallback auth file after cancellation. The overall adapter wait is bounded, not necessarily the underlying work. See the upstream providers README for details.

Snapshot `plan`, `note`, history keys and usage reflect remote/injected content and can contain account-identifying or attacker-supplied strings; errors and state/events/history can be sensitive. Do not log them without reviewing/redacting. Custom transports/backends/stores must avoid logging secrets; panic hooks can print arbitrary panic payloads even when a worker fails safely. Codex raw responses may transiently exist inside upstream retrieval. This crate does not log or guarantee secure memory erasure.

## Verify without real credentials or network

```text
cargo test --offline --locked
cargo test --offline --locked --features fixture
cargo clippy --offline --locked --all-targets --features fixture --no-deps -- -D warnings
```

Tests use in-memory synthetic keys, fake HTTP/store/backend and an auth file under this crate's `target`. The optional feature builds a synthetic child executable for the actual app-server protocol; no real Codex discovery, vault, remote request, or user credential file is used. Offline Cargo requires already-cached dependencies.

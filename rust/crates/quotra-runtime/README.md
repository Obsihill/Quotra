# quotra-runtime

An independently buildable, UI-agnostic coordinator for the existing `quotra-app-core`, `quotra-providers` snapshot types, and in-memory `quotra-core::UsageHistory`. It does not read a catalog, access credentials, create network transports, save settings/history, or integrate an application UI. Callers supply those pieces. No production provider adapters are included.

## API

- `UsageSource::fetch(&CancellationToken) -> Result<ProviderSnapshot, FetchError>`: synchronous injectable source, responsible for safe/redacted errors and cooperative cancellation. `FetchError::{Failed, NotConnected}` map to the app-core error/disconnection transitions. A panicking source becomes `Failed("provider panicked")` (the process's panic hook may still print its payload).
- `Clock::{now, monotonic}`: wall time for observations/events and monotonically nondecreasing elapsed time for deadlines; `SystemClock::default()` is provided. Tests can inject a fake clock and use manual `tick` or `wake` after advancing it.
- `Coordinator::new(catalog, sources, Arc<UsageHistory>, Arc<dyn Clock>)`: builds state from enabled catalog entries. Sources use catalog IDs, matched ASCII case-insensitively; duplicate enabled IDs, duplicate sources, and unknown/disabled source IDs are rejected. Catalog parsing/loading is the caller's job.
- `Coordinator::new_without_sampling(catalog, sources, clock)`: construct a coordinator that **never samples or holds a history**. Fetching, state and refresh scheduling continue; `last_sample_at` stays `None` and `Sampled` is never emitted. This is a permanent per-coordinator choice, not a runtime toggle. It needs no account identity and cannot create history series, including on stale fetch completion or source replacement. The default `new` behavior remains unchanged.
- `start(&mut self)`: start the optional scheduler, including an immediate refresh and, unless disabled, sample attempt. Alternatively call `tick(&self)` manually; in that mode another `tick` is needed for retries after an in-flight worker exits. `wake` notifies the background scheduler after an injected clock advances.
- `state()` returns a cloned `StateView`; `subscribe()` returns an `mpsc::Receiver<Event>` with subsequent `StateChanged` or `Sampled` views. Subscribe before reading the initial state to avoid missing changes (events may overlap that initial view). This legacy stream is **unbounded and lossless while connected**; consumers must drain or drop receivers. No UI-thread dispatch is performed.
- `subscribe_bounded(capacity)` opts into a bounded `mpsc::Receiver<Event>` (capacity must be positive; zero panics). Publication uses `try_send` and drops the **new** event when full, including `Sampled`; it never waits for a slow consumer. Queued events remain FIFO, not coalesced or guaranteed current. Treat them as wakeups and call `state()` after receiving; do not use this stream where every sample/event must be processed. The bound is per subscriber and counts events, not bytes or subscribers. Dropped receivers are pruned on the next publication; bounded senders close at shutdown, with already queued events still readable. The legacy sender lifetime remains unchanged: it stays connected while shared state exists, even for subscriptions created after shutdown.
- `clear_values(id)` invalidates in-flight results, clears the previous snapshot's untrusted `history_key`, resets window labels to catalog defaults, and queues a replacement fetch; `set_source(id, Some(source))` replaces a source and does the same, while `set_source(id, None)` removes it. IDs are matched as above. This does not revoke views or events already copied or queued, erase caller-owned history, or establish an account identity. `request_refresh()` queues one fetch per source, coalescing repeated requests while one is in flight. In manual mode call `tick` to run queued work.
- `shutdown(&mut self)` requests cancellation, stops publications, wakes and joins the scheduler and all retained worker handles. It is idempotent and also runs on drop. It can wait indefinitely for a source that ignores cancellation or blocks without a timeout. Existing synchronous provider functions do not implement this trait or guarantee cancellation; adapters must implement and bound that behavior.
- `shutdown_detached(&mut self)` is the opt-in UI-lifecycle alternative: commit stop, request cancellation, wake the scheduler, and drop its and the workers' join handles without waiting for those threads. It cannot kill or interrupt a synchronous fetch; a stuck worker can live indefinitely, retaining its source, cancellation token, thread/OS resources and anything the source itself owns. The scheduler exits when it observes stop. After detachment, later `shutdown()` or drop cannot join these threads, and repeated calls do nothing further. A blocked worker holds only a weak reference to coordinator state, so it does not by itself keep history, listeners or unrelated sources alive after the coordinator and scheduler release that state. Any source and its destructors must themselves have bounded behavior if resources must be reclaimed promptly.

Both shutdown methods serialize with publication via the coordinator mutex: no new event or provider result is published after the stop flag is set under that lock. Events queued earlier remain readable; calls racing before stop may complete and publish first. `shutdown_detached` is **non-joining, not a strict wall-clock deadline**: acquiring the mutex can wait for another scheduling pass, injected `Clock` method, sampling/history lock, allocation or other work holding it. Likewise dropping the coordinator and its owned sources can run user destructors. Use bounded/cooperative clock, history usage, source operations and destructors; if a hard deadline is required, isolate potentially blocking work in a separate process. No threads are forcibly terminated.

## Scheduling and state

Refresh starts immediately and repeats every 60 seconds (the refresh, sample and warmup intervals are constants, not runtime-configurable). Fetches run in separate threads; each provider has at most one in flight. A slow or failed provider does not prevent other providers from updating or refreshing, but a replacement for that same provider waits for its old fetch to return, potentially forever; replacing/removing a source does not cancel the old fetch. A worker panic is isolated when unwinding is enabled. Revision changes discard both stale success and stale error, and queue a fetch of the current source. A removed/replaced source stays alive for the duration of any fetch using it; an idle source is dropped outside the coordinator mutex. Normal errors preserve the last reading but prevent sampling; `NotConnected` clears it, as implemented by app-core.

Sampling uses app-core's `sample`: the first attempt is immediate; if no reading exists, it retries every 5 seconds up to 24 times, then samples every 10 minutes from the successful warmup or final retry. Only observations with `updated_at` and no error are eligible; their captured timestamp is used, and history deduplicates non-increasing timestamps. `Sampled` and `last_sample_at` indicate an eligible observation was processed, not necessarily that a new history point was inserted. No missing intervals are backfilled and late ticks schedule the next interval from the actual tick time. `last_refresh_at` records the most recent accepted **individual completion**, rather than C#'s batch completion time. Unlike C#'s global refresh guard/whole-batch publication, this bridge independently schedules providers and publishes each completion. Clock jumps backward violate the `Clock` contract; no deadline catch-up is attempted.

With `new_without_sampling`, there is no warmup or sampling deadline, history read, record or prune. The scheduler waits for refresh or a lifecycle wakeup instead of spinning on a missing sampling deadline. The coordinator retains only its current provider state, not a series per observation; it still exposes the snapshot's untrusted history key in state/events. On explicit clear/source changes it resets snapshot labels and the key; app-core can still preserve labels on other transitions such as disconnection. Fetch start, revision checks, source replacement, state publication and stop use the existing coordinator mutex. There is no coordinator history-read API or history lifecycle in this mode; history isolation follows from the absence of a history store, not from an identity or revision proof. Calls already holding the mutex may finish before a concurrent replacement or stop commits, and queued/copied state can be stale afterward.

This opt-out does **not** clear, bound, read, or modify any existing caller-owned history, prevent a source or consumer from accumulating/forecasting separately, or bound provider count, snapshot/key sizes, subscribers, legacy unbounded event queues, worker resources or copies returned to callers. Legacy `new` still samples into `UsageHistory`, whose total number of series is not globally bounded and whose keys do not prove identity. Neither constructor establishes account identity or authorizes multi-observation forecasting. External credential/account/reset changes remain invisible unless the caller signals them; the existing app-core revision wraps after `u64::MAX`, so stale-result rejection is not a non-reuse guarantee across arbitrary revision exhaustion. These behaviors are not repaired by the opt-out.

The caller owns the shared history and any persistence, subscribing to `Sampled` if desired. State/events can contain provider error text and history keys; treat them as potentially sensitive. This crate does not redact injected messages or limit the number of providers/threads.

## Isolated bounded-history experiment (not connected to Coordinator)

`isolated_history::IsolatedHistory` is an opt-in **independent** in-memory
building block, not an injectable `Coordinator` history backend. It uses one
opaque, non-reused sequence per observation and one `BoundedHistory` series per
observation/window, with at most one point per series. Snapshot `history_key`
(and the provider name) are deliberately ignored. Consequently two snapshots
are never combined, even if their unknown owners happen to be the same account.
This sacrifices cross-observation history and forecasts. It does not identify an
account or authenticate a snapshot; a source must itself supply coherent data.

- `new(max_series, retention)` uses the core store's configuration validation.
  `begin()` supersedes any outstanding ticket, and `complete(ticket, &snapshot,
  now)` consumes that ticket. Only the latest ticket from that exact store can
  complete. `invalidate()` rejects pending work; `remove` and `prune` also
  invalidate it, even when removing a foreign handle. The sequence is checked,
  never wraps, and fails closed at exhaustion. Different instances reject each
  other's tickets/handles even when counters coincide.
- Pass `now` from a trusted, injected wall clock. Capture times after `now` are
  rejected; an absent capture uses `now`. No implicit pruning or clock correction
  occurs. Backward jumps and stale timestamps can lead to old samples; a forward
  jump passed to `prune` can irreversibly delete valid data. Time authenticity,
  allowable age, and clock-jump policy remain caller responsibilities.
- Completion returns per-window core `RecordResult`s and an observation handle;
  windows can fail or be evicted independently, including within one completion.
  Core clamps finite values, rejects non-finite values and applies its global
  recency/key capacity cutoff. Each `points` call returns a copy for that exact
  observation and window; evicted, removed, pruned or foreign handles return empty.
  Copies already returned cannot be revoked. Equal timestamps use core's exact
  lexicographic key tie-break, not numeric sequence order.
- The store holds at most `max_series` points and series, with bounded internal
  key lengths and one pending sequence. The limit excludes caller-owned tickets,
  handles, snapshots, result/point copies, allocation overhead, and other runtime
  resources. Capacity can discard any observation; retention is explicit. A
  process restart creates an empty, separate store and no persistent identity.

The methods require exclusive access, but **this alone does not synchronize the
coordinator's lifecycle**. For a future integration, one shared lifecycle boundary
must atomically issue tickets before fetch, invalidate on *every* credential,
account, source and reset transition (including A→B→A), validate completion,
update state, and sample/read without using stale event copies. `ProviderState`'s
wrapping revision only tracks calls to `clear_values`/`set_source`; external
account changes can go undetected, snapshots do not carry verified account/epoch
provenance, and app-core falls back to provider ID. Merely subscribing to events,
wrapping this store in a separate mutex, or trusting `history_key` is not enough.
An integration also needs a reviewed clock and reset policy and a way to ensure
returned data cannot be used after the lifecycle changes. No production source,
widget, persistence, legacy history or forecasting behavior changes here. The
sampling opt-out above does not integrate this experiment. The widget's production
path uses the opt-out; its separate synthetic smoke path uses the default constructor
and retains its 65,536-observation cap per provider per run.

## Synthetic provenance/forecast tests (not production code)

`tests/synthetic_provenance_forecast.rs` is a private, in-memory test model,
not a public runtime API or integration. Its enum-valued sources and accounts are
fabricated, and observations explicitly carry those labels plus a checked,
non-reused, store-local epoch. Store-bound handles distinguish different model
instances even when their numeric epochs coincide. A single simulated lifecycle
serializes ticket issuance, transitions, completion, history access and forecast
calculation; an epoch change clears both windows and rejects old handles and
completions. A manually signalled unknown identity also clears both windows and
pending work; re-entry under the same synthetic labels creates a new epoch. A test
with two fixed independent models shows this does not invalidate the other model;
it is not a dynamic, integrated or globally bounded provider registry. Wrong
provenance, foreign store tickets, superseded work, stop, sequence/epoch
exhaustion, removal, pruning, stale/future timestamps and A→B→A are exercised.
It forecasts only from its current window's retained synthetic points, uses a
test-specific 15-minute freshness limit, and rejects backward read times. The
70,000-transition test checks its explicit two-series/three-point bounds; it does
not exercise 70,000 actual provider fetches or the widget.

The model assumes that *all* identity, credential, reset and source changes are
known and serialized with sampling; it cannot detect changes outside that boundary,
authenticate synthetic labels, bind a real response to an account, enforce a
clock policy, or revoke a forecast copy returned before a transition. Pruning on
a bad forward time can delete valid history. Capacity/retention can lose data.
The proof is limited to the exercised synthetic model and does not establish a
production identity scheme, account isolation, persistence, safe publication, or
forecast accuracy. Production sampling/forecasts must remain disabled until the
real identity and lifecycle contract is independently implemented and reviewed.

## Identity/lifecycle blocker: source comparison and negative regressions

At original source revision `814159d5bcfa8dcd9de1b0733b8f501fb5d5dc68`,
C# `UsageSampler.Sample` records the snapshot's `PrimaryHistoryKey` and persists
it. `ProviderUsage` falls back to provider ID when that key is missing. C# Claude
has partial account checks: `ClaudeAccountIdentity` derives account/organization
identity from profiles; `ClaudeUsageSource` also has token-hash or organization
fallbacks, and `ClaudeCliUsageProbe` compares identities before and after capture.
These are provider-specific checks, not a universal, atomic identity/lifecycle
contract: pre/post reads cannot detect A→B→A or the final-read/publication race.
C# `UsageService.ClearValues` advances a revision when explicitly called; it does
not prove that all external account changes were observed or delete old history.
The C# `UsageHistory` retains provider/window series, including empty keys on prune.

In Rust, app-core has the same provider-ID fallback, and its revision wraps;
`Coordinator` checks it at completion under its mutex, but only an explicit
`clear_values`/`set_source` changes it. `UsageSource::fetch` and
`ProviderSnapshot` do not carry authenticated account and lifecycle provenance.
The widget's normal path strips upstream history keys and constructs
`new_without_sampling`; its separate synthetic smoke path is not a production
identity mechanism. `tests/identity_lifecycle_blocker.rs` demonstrates two
negative cases using only synthetic inputs: (1) with sampling disabled, an
unreported A→B→A inside a gated fetch publishes B's value while A is current and
the revision remains unchanged; (2) direct calls to legacy app-core sampling in
fresh in-memory history join A and B under the provider fallback even after an
explicit clear and can yield a spurious depleting forecast. These are documented
limitations, not a claim that the production widget samples or persists history.
The first case also shows that disabling sampling alone does not authenticate
or invalidate the displayed current value.

Safe production forecasting still requires, for each supported source, a reviewed
way to authenticate the response's stable account and quota-window identity, and
an authoritative, non-reused lifecycle generation that observes **every** account,
credential, source and reset change, including external A→B→A. Ticket issuance,
invalidation, response validation, state publication, history mutation and
forecast access must be serialized against that lifecycle; unknown ownership must
fail closed. Prove how copied/queued/displayed results expire on transitions and
failures, define clock/reset and capacity/retention policies, and separately review
persistent identity, recovery and legacy history handling before any integration.
A credential fingerprint, provider ID, unverified snapshot key, separate history
mutex or this synthetic model does not supply those guarantees. Preserve existing
legacy files; do not infer their ownership or migrate/overwrite them implicitly.

## Verify

From this directory, with dependencies already cached:

```text
cargo test --offline --locked
cargo clippy --offline --locked --all-targets --no-deps -- -D warnings
```

Tests use synthetic sources and fake time; they perform no live service, credentials, OS registry, or user settings/history access. They exercise 65,537 sequential synthetic fetches with sampling disabled, concurrent source replacement (including A→B→A), late success/error and stop; a separate 100,000-observation stress test injects synthetic state transitions directly rather than spawning that many fetch threads. Cargo may need registry access when dependencies are not already cached; `--offline` prohibits that network access.

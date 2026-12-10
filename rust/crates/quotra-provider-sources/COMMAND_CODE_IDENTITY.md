# Command Code forecast identity: unavailable with the current integration

**Decision: do not attest or use the legacy Command Code history key for a
forecast.** This is a conservative result, not an implementation of stable
account-bound series. Keep the widget's current forecasting gate; do not infer
safety from a prefix, an allow-list, matching strings, a truncated digest, or a
successful fetch. The applicable API here is `CredentialStore::load/save/delete`,
`command_code::fetch_with_key`, `UsageSource::fetch`, `ProviderSnapshot`, the
runtime's `Coordinator`, and `UsageHistory`. We have not established that no
other Command Code API or a revised application architecture could solve this.

## Partial mitigation now in place

`ProviderSource` compares the starting credential with the last credential
observed by that source instance, and re-reads it after the request sequence
(including errors). A detected change, missing/unreadable credential or timeout
returns `NotConnected`, so the runtime clears prior values and discards the
response. A switch noticed at the start deliberately consumes a refresh; a later
refresh may fetch with the new key. Clones share the check and one-in-flight
gate. The exact last key is retained in memory and never intentionally logged or
persisted; there is no secure-erasure guarantee.

These checks do not notify the runtime when another process changes the vault.
The previous observation may remain visible/sampled until a refresh. A→B→A
between the two reads is indistinguishable from no change; an external switch
immediately after the final read can race publication and later sampling. The
checks do not establish server-side account, organization, plan, window, or
billing provenance. Explicit `clear_values` helps only for changes coordinated
by the caller. Cancellation/timeout cannot interrupt an already running call,
but the adapter discards its late result. This is partial hardening, not account
parity or an atomic invalidation/publication transaction.

The widget replaces every successful provider history key with an ephemeral
per-observation key and does not read or write history files. Previously written
files are left in place, not migrated or erased. Forecast identity is not
attested, so production forecasts remain disabled.

## Evidence and indistinguishability

The original `src/Quotra.WinUI/Services/CommandCodeUsageSource.cs` loads one
key, performs `whoami`, credits and subscription sequentially with that key,
chooses org ID (otherwise user ID, otherwise the API key), hashes it to 16 hex
characters, and appends the raw plan ID. The Rust port does the same. `whoami`
chooses a namespace; the consumed credits and subscription fields supply no
verified binding to that namespace, no version tying all three responses
atomically together, and no credential/account revision. In particular the
parser does not verify account metadata even if an injected response includes
it. This is about what this client consumes, not a claim about everything the
remote service could offer. Endpoint query text may itself contain an org ID.

Two executions can have identical observed values and legacy keys while the
credential or effective billing owner changes after `load`, during requests,
after return, or before sampling. `CredentialStore::load` exposes a value, not
an atomic revision or change subscription: comparing before and after misses
A→B→A, and even a last-moment reread can race the subsequent commit. The
runtime revision only changes when the caller explicitly calls `clear_values`
or replaces a source; externally changing the vault does not notify it. The
source returns only a snapshot, with no bound generation or commit operation;
`UsageHistory::record` has no conditional revision and sampling occurs later.
Thus a producer-only patch cannot atomically validate before publication *and*
storage against changes outside its synchronization domain. The same problem
applies to cached events/UI snapshots, and external changes by another process
or a different owner of the store. Concurrent processes have no common lock or
transaction in these APIs.

Other counterexamples: two users in the same org are mapped to the same key;
whether their quota is actually shared is not proven here. Equal org and user
ID strings alias even before hashing because their types are not domain
separated. A missing identity falls back to a hash of the bearer credential;
rotations then fragment the series and do not prove the owner. The 64-bit
truncated SHA-256 key has unavoidable collisions for a sufficiently large input
domain; equality cannot establish equality of full identities. Even an
untruncated digest would be probabilistic, and unsalted hashes can leak
low-entropy identifiers. A period reset is not part of the key. Remote plan
strings are concatenated verbatim: a malicious or malformed plan ID can put
sensitive text in the key even when the parser recognizes the plan prefix.
Existing `ProviderSnapshot` and its `Debug`/serialization, history, URLs,
errors and logs must be treated as potentially sensitive; do not emit or persist
them merely because their syntax appears safe. This crate's existing API is
unchanged for C# parity and is **not** a forecast attestation API.

A cross-process restart deterministically regenerates the same legacy key. A
history loaded from another owner/process can therefore merge into the new
series. Conversely, a counter-based ephemeral key restarted at zero can collide
with persisted data. The current history file contains no authenticated owner,
generation, or atomic compare-and-swap protocol. Existing string allow-lists do
not establish provenance, ownership or safe migration.

## Requirements for a future implementation

* Establish, from authoritative service semantics, the actual quota owner and
  organization, provider, plan/cap, window and cycle (including reset) for the
  exact credits observation and subscription, not a subsequent unrelated login.
  Require a trustworthy snapshot/version tying those fields together or a
  documented equivalent; if any are missing, contradictory or unverified, fail
  closed. Unknown reset/cycle cannot establish continuity. Treat account and
  organization identifiers as sensitive; never export or log them or bearers.
* Introduce an owner-controlled credential source with an unforgeable,
  non-reused generation, advanced for **every** effective credential/account
  or configuration change, including A→B→A and same-account credential
  rotations. Capture the generation and credential together before fetching.
  Prohibit writes outside that owner or use a shared, correctly synchronized
  cross-process transactional source. A background poll is not a substitute.
* Commit the observation, account/plan/window identity, revision validation,
  UI publication and storage eligibility under the *same* coordinator
  transaction as invalidation; no plain check-then-publish or check-then-record.
  Reject late completions even when the same key returns, invalidate cached UI
  views and queued work, and rotate/discard on any relevant account, org, plan,
  window or cycle change. Account rotations may reuse historical series only
  after authenticated equivalence is established; otherwise start empty.
* Allocate opaque series identifiers within a protected mapping that compares
  full typed owner identities and detects candidate-ID collisions. A random ID
  alone gives only probabilistic uniqueness; reserve/check each candidate
  transactionally against all extant IDs and retry or fail on collision. Scope
  secondary windows separately. Never encode bearer, raw owner or untrusted
  plan in public keys, logs, UI, diagnostics or persisted series names.
* For persistence, either never load old ephemeral series into the namespace
  used by new sessions, or provide a protected, durable, transactional mapping
  and monotonic generation shared by all processes, with atomic record/commit,
  crash recovery and explicit owner verification. A generated namespace or
  prefix without collision checks and store isolation is not proof. Do not
  migrate legacy keys by syntax. If the surrounding history cannot provide
  these invariants, keep `validated_identity = None` and the forecast unknown.

Even that design depends on the server's authenticated semantics, external
credential change control, correct transaction boundaries and storage
permissions. This repository has not verified those properties against the
real service, Windows vault, other processes or the widget. Secure erasure is
not guaranteed. Untrusted transports and panic hooks can also leak data. No
real credentials, vault, settings, registry or production network are used by
these tests.

## Executable counterexamples

`cargo test --offline --locked --test command_identity_limits` runs synthetic
injected transports/stores. Tests verify that an in-flight credential switch is
detected and clears previous values, a later refresh recovers, and a timed-out
late completion is discarded. They also demonstrate A→B→A and a switch after
the final read still passing, explicit revision rejection, a switch after
acceptance but before sampling, same-account rotation, distinct users in one
org, changed org/plan/reset, org/user namespace alias, missing identity fallback,
ignored contradictory billing metadata, untrusted plan injection and legacy
cross-process history reuse. The cross-process case runs a separate synthetic
test executable and reads a scratch history file. These tests exhibit weaknesses
in the client, not proof of remote server behavior. They do not establish that
races are fixed or that live settings changes are observed.

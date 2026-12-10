# quotra-core

Shared Rust port of `src/Quotra.Shared/Forecast` (independently buildable with
`cargo test --manifest-path rust/crates/quotra-core/Cargo.toml`). The original C#
remains untouched.

## Public API

- `UsageWindow`, `UsagePoint` (`at: DateTime<FixedOffset>`, `used: f64`).
- `UsageHistory::{new, key, total_samples, record, points, prune, load, save}`;
  its public `retention` is a `chrono::Duration` and defaults to seven days.
  Load returns `(history, warning)`; save returns `Option<String>`.
- `ForecastOptions`, `ForecastStatus`, `ForecastResult`, `compute`.
- `forecast_rate`, `forecast_short`, `forecast_detail`, `duration`.
- `bounded_history::{BoundedHistory, SeriesKey, RecordResult, PruneResult}`:
  an **opt-in, separate in-memory** store described below. It is not a
  replacement for `UsageHistory` in the runtime.

## Opt-in bounded history (not connected to the widget or runtime)

`BoundedHistory::new(max_series, max_samples_per_series, retention)` requires
positive limits, a nonnegative `chrono::Duration`, and a non-overflowing product
of the limits. It starts empty and has **no file, clock, credential, provider,
forecast, runtime, or UI access**. `SeriesKey::new(provider, account, generation,
window)` rejects empty/whitespace-only or >128-byte UTF-8 components. The three
components are opaque exact strings: no delimiter concatenation, normalization,
case folding, or identity inference. `window` is separately typed. Key debug
formatting is redacted, but getters and eviction results expose the component
values: use non-secret opaque identifiers, not tokens, and protect memory/logs.

The caller must **prove** account ownership, canonicalize identities reliably,
assign a non-reused generation to each quota/reset or other isolation epoch, and
bind every observation to the correct still-current account/epoch before calling
`record`. Merely giving the constructor a nonempty account string does not prove
anything. Missing/untrusted identity must be dropped or isolated per observation,
not mapped to a provider ID. An eviction must never lead to recycling a key for a
different observation/account. Unique per-observation keys avoid mixing unknown
accounts, but cannot produce a cross-observation forecast. There is no persistent
identity namespace or cross-process uniqueness guarantee.

`record(&key, used, at)` rejects non-finite values and timestamps not strictly
newer than the last point in that exact present key, compares absolute instants,
and clamps finite usage to [0,1]. Accepted points beyond the per-series limit
remove the oldest point and report `dropped_oldest`. At the global series limit,
the new series competes with all existing series (even other accounts) by newest
sample timestamp, then exact key `(provider, account, generation, window)` in
ascending lexicographic order (primary before secondary). The smallest candidate
loses: the new series is rejected with `BelowCapacityCutoff`, or the exact
existing key is returned as `evicted`. No other data is ever attached to the new
key. Limit eviction is global, not per-account; inspect results if losing another
account's *in-memory* history matters. Old or future-dated observations influence
this ordering; use trusted/corrected times and validate future timestamps outside
the store. Inserting into an existing key does not invoke global eviction.

`prune(now)` removes points strictly before `now - retention`, deletes fully empty
series and returns their sorted exact keys plus the number of points removed.
Underflow saturates at the earliest UTC instant. Pruning is explicit, not automatic;
no expiry occurs merely because time passes. A forward wall-clock jump can erase
valid data; a backward jump does not undo erasure, and non-increasing timestamps
remain rejected while a key exists. `remove(&key)` deletes one exact key and
returns its point count; using a new generation isolates a reset without touching
other keys. Neither remove, prune, nor capacity eviction retains tombstones: an
old key can be recorded anew after removal with no prior timestamp guard. The
caller must invalidate stale in-flight completions and prevent old epochs from
being resurrected. A mutex around the store serializes operations but does not
by itself make account validation, runtime state, sampling, returned point copies,
or reset handling one atomic transaction. Perform those checks under a shared
lifecycle/revision boundary; do not use this structure to assert that the existing
runtime provides that guarantee.

The configured limits bound retained series, samples, and key component lengths,
not exact allocator bytes, caller-owned keys, returned point copies/results, or
other program resources. An attacker may cause eviction within those limits.
There is no persistence, legacy import/migration, authentication, secure erasure,
or protection against hostile local processes. In particular, the existing
`UsageHistory` and C# formats are intentionally untouched: do not delete, replace,
or infer ownership of any existing history file. C# and `UsageHistory` use a
`provider|window` string, explicit retention, 1008 points per series, and leave
empty series after pruning; their on-disk/load behavior remains unchanged. C# does
not implement this new bounded policy.

The runtime's legacy constructor still takes `Arc<UsageHistory>` and app-core
falls back to a provider ID when a history key is absent. The widget's production
path opts out of runtime sampling, history persistence and prediction. Its separate
synthetic smoke path uses process-local per-observation keys and fails closed after
65,536 observations per provider per run. This opt-in API **does not lift that
smoke cap** or authorize connecting account histories or forecasts. Any future
integration needs a separately reviewed identity, revision, clock, reset and
lifecycle design; no production behavior changes merely by adding it.

For example, with synthetic already-validated identities:

```rust
use chrono::{Duration, Utc};
use quotra_core::{UsageWindow, bounded_history::{BoundedHistory, SeriesKey, RecordResult}};
let mut history = BoundedHistory::new(32, 1008, Duration::days(7)).unwrap();
let key = SeriesKey::new("synthetic-provider", "synthetic-account", "epoch-1", UsageWindow::Primary).unwrap();
assert_eq!(history.record(&key, 0.2, Utc::now().fixed_offset()),
    RecordResult::Stored { evicted: None, dropped_oldest: false });
assert_eq!(history.points(&key).len(), 1);
```

## Legacy `UsageHistory` behavior

The history file uses the existing `provider|Primary`/`provider|Secondary`
keys and `at`/`used` fields. Reads sort and clamp without applying the sample
cap; records enforce the 1008-point cap. Pruning is explicit. Save writes a
sibling `.tmp` and replaces the destination. History is synchronized and
queries return copies. Forecast inputs may be unordered; future and old points
are excluded; the most recent reset or median-based gap cuts the series.

Tests cover all scenario categories from the original self-test, plus history,
gap boundaries and a fixture generated by the original C# implementation.
The source's existing `[..^4]` truncation for exact-hour remaining text is
intentionally preserved for output compatibility.

## Differences and limits

- The original C# `ForecastSelfTest.Run/Print` reporting API is not ported;
  equivalent scenarios are Rust integration tests instead.
- Numeric formatting always uses a dot rather than C#'s current culture.
- Non-finite input, invalid custom options, out-of-range dates, overflowing
  `TimeSpan` calculations, malformed/null DTO members, and unusual non-RFC3339
  date forms have not been proven behavior-identical to .NET. Non-finite
  history values return a save warning rather than serializing a number.
- Error messages use Rust OS error text and approximate .NET exception class
  names, so error detail is not guaranteed byte-identical.
- No UI sampler, scheduler, or application wiring is provided by this crate.

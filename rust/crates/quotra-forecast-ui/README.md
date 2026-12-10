# quotra-forecast-ui

Standalone, side-effect-free presentation adapter for a runtime `ProviderState` and
`quotra_core::UsageHistory`. It does not modify a widget, fetch, sample, persist,
read credentials or choose an account. `cargo test --offline --locked` runs only
synthetic in-memory cases. `quotra-app-core` transitively brings provider/network
libraries into the build, but this adapter invokes none of them.

## Integration API

Add path dependency `quotra-forecast-ui = { path = "../quotra-forecast-ui" }`.
The UI owner must take a consistent accepted provider snapshot and corresponding
history from its coordinator, establish a safe identity as described below, choose
its local offset, and call:

```rust
use quotra_forecast_ui::{present, ForecastView, PresentationPolicy};
use quotra_app_core::ProviderState;
use quotra_core::UsageHistory;
use chrono::{DateTime, FixedOffset};

fn make_cell(state: &ProviderState, history: &UsageHistory,
             validated_identity: Option<&str>, now: DateTime<FixedOffset>) {
    let cell = present(state, history, validated_identity, now, &PresentationPolicy::default());
    if !cell.visible { return; }
    // Render cell.remaining as the battery; map cell.severity to theme colors.
    // Normally show cell.default_text; replace it with cell.hover_text on hover.
    // Show cell.tooltip and expose cell.accessibility_text to assistive technology.
    match cell.forecast {
        ForecastView::Known(_) => { /* render the forecast */ }
        ForecastView::Unknown { .. } => { /* render "측정 중" */ }
    }
}
```

`Unknown` is a structured absence of a forecast, not a zero rate. The model does
not return the identity, provider name, labels, plan, note or raw errors. A UI
can render trusted catalog name and window label separately, and prefix a
suitably trusted name to the accessibility text. Never log the complete
`ProviderState` or a series identity; upstream strings can contain secrets. The
adapter is primary-only; secondary-only providers are invisible, exactly as the
original widget's primary filter. Secondary samples cannot supply a primary
forecast. Gauge levels are remaining, not used, and zero used is a valid value.

## Identity and concurrency contract — required

`validated_identity` must be the exact key used when safely recording each
observation into this `UsageHistory`, and `state.history_key` must be explicitly
present and equal byte-for-byte. Missing, blank or mismatched keys are unknown;
the adapter deliberately never falls back to `state.history_key()`'s catalog ID
or searches/merges other keys. The caller's validation is an **attestation**, not
something string equality can prove. It must guarantee:

* Each key represents exactly one verified account, provider, quota/window and
  configuration/plan; it is stable for that same series and distinct from all
  others in the history. Do not derive it from or expose bearer tokens or raw
  account IDs. Handle hash collisions and key reuse; a truncated hash is not an
  absolute proof of uniqueness. Account identifiers can themselves be sensitive.
* Capture and bind the verified identity to the same successful observation that
  supplies `state.primary`. Invalidate in-flight requests and cached UI views on
  account/credential/window changes. Record using that same identity, and ensure
  histories from previous processes or storage cannot collide with newly issued
  ephemeral keys. A provider-only key, stale `history_key`, labels, or a key
  assigned later based only on the current login cannot establish provenance.
* Pass `None` if identity cannot be established. Do not merge observations to
  manufacture enough samples. Isolated per-observation keys are safe only if
  collision-free in the history's lifetime, but intentionally cannot accumulate
  multiple observations and therefore normally stay `측정 중`.

The current widget sources isolate Claude/Codex/OpenCode observations, whereas
Command Code exposes a truncated account-hash + plan key and its persistence
uses an allow-list. That is useful scoping, not a guarantee against hash
collision, account changes during fetching, or unsafe cross-process key reuse.
Verify the whole producer/persistence lifecycle before attesting any key. This
crate cannot authenticate the identity or guarantee consistency of a concurrently
mutating external store. It reads one exact primary series, excludes points
newer than the accepted snapshot, and never changes state or history.

## Original behavior and intentional limits

Compared against revision `814159d5bcfa8dcd9de1b0733b8f501fb5d5dc68`:

* `WidgetWindow.xaml.cs` displays a cell only for primary values, battery level
  `1 - used`, short forecast normally, and `남음 N% · 리셋 ...` on hover without
  changing layout. It shows `측정 중` and sample count/span in the tooltip when
  collecting. This crate exposes both strings, status and accessibility data but
  neither implements hover/layout/theme/automation nor supplies an actual UI.
* `ProviderCell.xaml` supplies provider name, primary window label, tint and
  hover visuals around the gauge. Those UI concerns and monogram/high contrast
  remain the consumer's responsibility. `Palette.cs` uses used-quota severity
  thresholds >=70% watch, >=90% critical; exposed as an enum, not colors.
* Forecast math and Korean short strings are delegated to `quotra-core` with its
  defaults (two samples spanning 10 minutes; last 3 hours; reset-drop and gap
  segmentation). The repository's separate engine differential is not a UI
  differential; these tests do not establish full visual/runtime parity.
* The original status tooltip includes name, raw error and note. This adapter
  omits all untrusted strings, retaining safe status and last-success time in
  the supplied `now` offset. This fixed offset may be wrong for the historical
  success time across a DST transition; a UI needing historical local-time
  accuracy must supply timezone-aware formatting separately. It also omits aggregate
  empty-state messaging, descriptions, icons, focus, and detailed log forecasts.
* Original code may continue forecasting from stale retained values. Here the
  observation and latest eligible sample must each be no older than the
  explicitly configurable `PresentationPolicy::max_age` (default 30 minutes), and
  future/missing timestamps, elapsed known reset, non-finite data, invalid policy,
  or insufficient samples yield `Unknown`. A recent failed fetch retains the
  previous forecast, while reporting failure; once old it becomes unknown. This
  is a conservative safety departure, not original parity. Hover can still show
  retained values, with stale/error indication in the tooltip.
* Reset expiry suppresses prediction until a refreshed observation provides a
  future reset or no reset; unknown resets cannot identify a cycle boundary.
  The engine's drop threshold may miss resets with little usage change, and
  absence of reset information does not prove continuity. A stricter integration
  should rotate/discard the series on verified reset or quota changes.

Re-run after integration, including actual UI-thread hover/accessibility tests
and synthetic identity-switch races. No live service, account, persistence or
visible widget integration is tested here.

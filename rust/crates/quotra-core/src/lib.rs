//! Platform-independent port of Quotra's shared usage forecasting and history.
//! Times retain their original UTC offsets; time comparisons use absolute instants.

pub mod bounded_history;
pub mod forecast;
pub mod history;

pub use forecast::{compute, duration, forecast_detail, forecast_rate, forecast_short, ForecastOptions, ForecastResult, ForecastStatus};
pub use history::{UsageHistory, UsagePoint, UsageWindow, MAX_SAMPLES_PER_SERIES};

use crate::Row;
use chrono::{DateTime, Duration, Utc};
use quotra_core::{compute, ForecastOptions, ForecastStatus, UsagePoint};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Forecast {
    #[default]
    Unavailable,
    Collecting,
    Idle,
    Estimate {
        minutes: i64,
        rate: f64,
        resets_first: bool,
    },
}

#[derive(Default)]
pub(crate) struct History {
    points: Vec<UsagePoint>,
    window: (bool, String),
    reset: Option<i64>,
}

impl History {
    // Owned by one bound source. Only successful, marker-matched observations
    // are sampled; UI refreshes of an existing observation never add points.
    pub(crate) fn update(&mut self, row: &Row, at: DateTime<Utc>, now: DateTime<Utc>) -> Forecast {
        use Forecast::*;
        let primary =
            (row.id == "claude" && row.primary_label == "5시간") || row.secondary.is_none();
        let (left, label, reset) = if primary {
            (row.primary, &row.primary_label, row.primary_reset)
        } else {
            (row.secondary, &row.secondary_label, row.secondary_reset)
        };
        let Some(left) = left.filter(|v| v.is_finite()) else {
            return Unavailable;
        };
        let window = (primary, label.clone());
        let used = 1.0 - left;
        let options = ForecastOptions {
            min_span: Duration::seconds(45),
            ..Default::default()
        };
        if at > now
            || now - at > options.recent_window
            || reset.is_some_and(|r| r <= now.timestamp())
        {
            *self = Self::default();
            return Unavailable;
        }
        if self.window != window
            || self
                .reset
                .zip(reset)
                .is_some_and(|(a, b)| a.abs_diff(b) > 5)
            || self.reset.is_some_and(|r| r <= at.timestamp())
            || self
                .points
                .last()
                .is_some_and(|p| p.at > at || used < p.used)
        {
            *self = Self::default();
        }
        self.window = window;
        self.reset = self.reset.or(reset);
        let at = at.fixed_offset();
        if self.points.last().is_none_or(|p| p.at < at) {
            self.points.retain(|p| at - p.at <= options.recent_window);
            if self.points.len() >= 1024 {
                self.points.remove(0);
            }
            self.points.push(UsagePoint { at, used });
        }
        let until = reset
            .or(self.reset)
            .and_then(|t| DateTime::<Utc>::from_timestamp(t, 0))
            .map(|t| t.fixed_offset());
        let result = compute(
            &self.points,
            used,
            now.fixed_offset(),
            until,
            Some(&options),
        );
        match result.status {
            ForecastStatus::Collecting => Collecting,
            ForecastStatus::Idle => Idle,
            ForecastStatus::Depleted => Unavailable,
            _ => result.time_left.map_or(Unavailable, |left| Estimate {
                minutes: ((left.num_seconds() as f64 / 60.).round() as i64).max(1),
                rate: result.rate_per_hour * 100.,
                resets_first: result.status == ForecastStatus::ResetsFirst,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Forecast::*;
    #[test]
    fn samples_and_resets() {
        let mut h = History::default();
        let mut r = crate::demo_rows_at(1000)
            .unwrap()
            .into_iter()
            .find(|r| r.id == "codex")
            .unwrap();
        let t = |s: i64| DateTime::from_timestamp(1000 + s, 0).unwrap();
        assert_eq!(h.update(&r, t(0), t(0)), Collecting);
        assert_eq!(h.update(&r, t(0), t(60)), Collecting);
        r.secondary = Some(0.85);
        assert!(
            matches!(h.update(&r,t(60),t(60)),Estimate{minutes:85,rate,resets_first:false} if (rate-60.).abs()<1e-6)
        );
        r.secondary = Some(0.95);
        assert_eq!(h.update(&r, t(120), t(120)), Collecting);
        assert_eq!(h.update(&r, t(180), t(180)), Idle);
        r.secondary_reset = Some(1500);
        assert_eq!(h.update(&r, t(240), t(240)), Collecting);
        r.secondary = Some(0.94);
        assert!(matches!(
            h.update(&r, t(300), t(300)),
            Estimate {
                resets_first: true,
                ..
            }
        ));
        assert_eq!(h.update(&r, t(300), t(501)), Unavailable);
    }
}

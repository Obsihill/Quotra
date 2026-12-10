//! Opt-in, in-memory bounded history. No identity is inferred or authenticated.
//! See the crate README before connecting this to any account or runtime.
use crate::{UsagePoint, UsageWindow};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use std::collections::{btree_map::Entry, BTreeMap, BTreeSet, VecDeque};
use std::fmt;

/// Maximum UTF-8 bytes in each opaque key component.
pub const MAX_KEY_COMPONENT_BYTES: usize = 128;

/// An exact, structured series identity. Components are not normalized or parsed.
/// The caller must verify the account and assign a non-reused generation.
/// These values are not credentials and must not contain secrets.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SeriesKey {
    provider: String,
    account: String,
    generation: String,
    window: u8,
}

impl fmt::Debug for SeriesKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SeriesKey([REDACTED])")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidKey;

impl SeriesKey {
    /// Rejects empty, whitespace-only and overlong components. Otherwise compares
    /// the exact bytes, so callers must canonicalize verified IDs before calling.
    pub fn new(
        provider: &str,
        account: &str,
        generation: &str,
        window: UsageWindow,
    ) -> Result<Self, InvalidKey> {
        if [provider, account, generation]
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > MAX_KEY_COMPONENT_BYTES)
        {
            return Err(InvalidKey);
        }
        Ok(Self {
            provider: provider.to_owned(),
            account: account.to_owned(),
            generation: generation.to_owned(),
            window: match window {
                UsageWindow::Primary => 0,
                UsageWindow::Secondary => 1,
            },
        })
    }
    pub fn provider(&self) -> &str {
        &self.provider
    }
    pub fn account(&self) -> &str {
        &self.account
    }
    pub fn generation(&self) -> &str {
        &self.generation
    }
    pub fn window(&self) -> UsageWindow {
        match self.window {
            0 => UsageWindow::Primary,
            _ => UsageWindow::Secondary,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidConfig {
    ZeroLimit,
    NegativeRetention,
    SampleLimitOverflow,
}

/// Record results make all capacity removals and rejections explicit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordResult {
    Stored {
        evicted: Option<SeriesKey>,
        dropped_oldest: bool,
    },
    NonFinite,
    NonIncreasing,
    /// The new series ranks at or below the least-recent existing series.
    BelowCapacityCutoff,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruneResult {
    pub removed_samples: usize,
    /// Fully emptied keys, sorted by exact structured key, not recency.
    pub removed_series: Vec<SeriesKey>,
}

/// Explicitly configured in-memory series and point limits. Methods require
/// exclusive access; callers needing sharing must synchronize the entire operation.
pub struct BoundedHistory {
    max_series: usize,
    max_samples_per_series: usize,
    retention: Duration,
    series: BTreeMap<SeriesKey, VecDeque<UsagePoint>>,
    // Exactly one entry per nonempty series, indexed by its newest sample.
    recency: BTreeSet<(DateTime<FixedOffset>, SeriesKey)>,
    total_samples: usize,
}

impl BoundedHistory {
    pub fn new(
        max_series: usize,
        max_samples_per_series: usize,
        retention: Duration,
    ) -> Result<Self, InvalidConfig> {
        if max_series == 0 || max_samples_per_series == 0 {
            return Err(InvalidConfig::ZeroLimit);
        }
        if retention < Duration::zero() {
            return Err(InvalidConfig::NegativeRetention);
        }
        if max_series.checked_mul(max_samples_per_series).is_none() {
            return Err(InvalidConfig::SampleLimitOverflow);
        }
        Ok(Self {
            max_series,
            max_samples_per_series,
            retention,
            series: BTreeMap::new(),
            recency: BTreeSet::new(),
            total_samples: 0,
        })
    }

    pub fn series_count(&self) -> usize {
        self.series.len()
    }
    pub fn total_samples(&self) -> usize {
        self.total_samples
    }
    pub fn points(&self, key: &SeriesKey) -> Vec<UsagePoint> {
        self.series
            .get(key)
            .map(|p| p.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Records a finite usage value (clamped to [0, 1]) at a strictly increasing
    /// absolute instant. A new series competing at capacity is ranked with existing
    /// series by (last timestamp, structured key); the smallest loses. No clock is
    /// read, no retention is implicitly applied, and rejection changes nothing.
    pub fn record(
        &mut self,
        key: &SeriesKey,
        used: f64,
        at: DateTime<FixedOffset>,
    ) -> RecordResult {
        if !used.is_finite() {
            return RecordResult::NonFinite;
        }
        if let Some(points) = self.series.get_mut(key) {
            let last = points.back().expect("bounded series must not be empty").at;
            if at <= last {
                return RecordResult::NonIncreasing;
            }
            self.recency.remove(&(last, key.clone()));
            points.push_back(UsagePoint {
                at,
                used: used.clamp(0.0, 1.0),
            });
            let dropped_oldest = points.len() > self.max_samples_per_series;
            if dropped_oldest {
                points.pop_front();
            } else {
                self.total_samples += 1;
            }
            self.recency.insert((at, key.clone()));
            return RecordResult::Stored {
                evicted: None,
                dropped_oldest,
            };
        }

        let mut evicted = None;
        if self.series.len() == self.max_series {
            let oldest = self
                .recency
                .first()
                .expect("full history has an indexed series");
            if (at, key) <= (oldest.0, &oldest.1) {
                return RecordResult::BelowCapacityCutoff;
            }
            let (old_at, old_key) = self.recency.pop_first().expect("checked above");
            let removed = self
                .series
                .remove(&old_key)
                .expect("index must match series");
            debug_assert_eq!(removed.back().unwrap().at, old_at);
            self.total_samples -= removed.len();
            evicted = Some(old_key);
        }
        let point = UsagePoint {
            at,
            used: used.clamp(0.0, 1.0),
        };
        match self.series.entry(key.clone()) {
            Entry::Vacant(entry) => {
                entry.insert(VecDeque::from([point]));
            }
            Entry::Occupied(_) => unreachable!("new key checked above"),
        }
        self.recency.insert((at, key.clone()));
        self.total_samples += 1;
        RecordResult::Stored {
            evicted,
            dropped_oldest: false,
        }
    }

    /// Explicitly remove one exact key, returning the number of samples removed.
    /// No tombstone is retained: the caller must reject stale asynchronous writes.
    pub fn remove(&mut self, key: &SeriesKey) -> usize {
        if let Some(points) = self.series.remove(key) {
            self.recency
                .remove(&(points.back().expect("nonempty series").at, key.clone()));
            self.total_samples -= points.len();
            points.len()
        } else {
            0
        }
    }

    /// Removes samples strictly older than `now - retention`, including emptied
    /// series. Underflow saturates at the earliest UTC instant. The caller supplies
    /// wall time and must guard against erroneous forward clock jumps.
    pub fn prune(&mut self, now: DateTime<FixedOffset>) -> PruneResult {
        let floor = now
            .with_timezone(&Utc)
            .checked_sub_signed(self.retention)
            .unwrap_or(DateTime::<Utc>::MIN_UTC);
        let mut removed_samples = 0;
        let mut removed_series = Vec::new();
        self.series.retain(|key, points| {
            let last = points.back().expect("nonempty series").at;
            while points.front().is_some_and(|p| p.at < floor) {
                points.pop_front();
                removed_samples += 1;
            }
            if points.is_empty() {
                self.recency.remove(&(last, key.clone()));
                removed_series.push(key.clone());
                false
            } else {
                true
            }
        });
        self.total_samples -= removed_samples;
        PruneResult {
            removed_samples,
            removed_series,
        }
    }
}

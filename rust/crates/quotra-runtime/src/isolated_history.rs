//! An independent, opt-in history experiment for observations without proven identity.
//! This is not connected to `Coordinator`; see the runtime README before using it.
use chrono::{DateTime, Duration, Utc};
use quotra_core::{
    bounded_history::{BoundedHistory, InvalidConfig, PruneResult, RecordResult, SeriesKey},
    UsagePoint, UsageWindow,
};
use quotra_providers::ProviderSnapshot;
use std::sync::Arc;

// The marker binds tickets and handles to one store even if two counters coincide.
struct StoreMarker;

/// A single-use completion ticket. It cannot be cloned or constructed by callers.
pub struct Ticket {
    marker: Arc<StoreMarker>,
    sequence: u64,
}

/// A handle to one observation only; it does not identify an account.
#[derive(Clone)]
pub struct Observation {
    marker: Arc<StoreMarker>,
    sequence: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeginError {
    SequenceExhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionError {
    StaleOrForeignTicket,
    FutureCapture,
}

/// Individual windows can be independently rejected or evicted by capacity.
pub struct Completion {
    pub observation: Observation,
    pub primary: Option<RecordResult>,
    pub secondary: Option<RecordResult>,
}

/// A bounded, per-observation store. All lifecycle operations require exclusive
/// access; callers sharing it must serialize them with their source lifecycle.
pub struct IsolatedHistory {
    marker: Arc<StoreMarker>,
    next_sequence: u64,
    pending: Option<u64>,
    history: BoundedHistory,
}

impl IsolatedHistory {
    pub fn new(max_series: usize, retention: Duration) -> Result<Self, InvalidConfig> {
        Ok(Self {
            marker: Arc::new(StoreMarker),
            next_sequence: 0,
            pending: None,
            // Each observation/window can have at most one point.
            history: BoundedHistory::new(max_series, 1, retention)?,
        })
    }

    /// Start a new fetch, invalidating any earlier outstanding ticket. Exhaustion
    /// invalidates the old ticket too and never wraps or reuses an observation key.
    pub fn begin(&mut self) -> Result<Ticket, BeginError> {
        self.pending = None;
        let sequence = self
            .next_sequence
            .checked_add(1)
            .ok_or(BeginError::SequenceExhausted)?;
        self.next_sequence = sequence;
        self.pending = Some(sequence);
        Ok(Ticket {
            marker: self.marker.clone(),
            sequence,
        })
    }

    /// Call at every source, credential, identity, or reset lifecycle change.
    pub fn invalidate(&mut self) {
        self.pending = None;
    }

    /// Consume a ticket and insert its snapshot as a new, isolated observation.
    /// `now` is supplied by the caller; future capture timestamps are rejected.
    /// Even a rejected completion consumes the ticket. Missing capture uses `now`.
    pub fn complete(
        &mut self,
        ticket: Ticket,
        snapshot: &ProviderSnapshot,
        now: DateTime<Utc>,
    ) -> Result<Completion, CompletionError> {
        if !Arc::ptr_eq(&self.marker, &ticket.marker) || self.pending != Some(ticket.sequence) {
            return Err(CompletionError::StaleOrForeignTicket);
        }
        self.pending = None;
        let at = snapshot.captured_at.unwrap_or(now);
        if at > now {
            return Err(CompletionError::FutureCapture);
        }
        let observation = Observation {
            marker: self.marker.clone(),
            sequence: ticket.sequence,
        };
        let primary = snapshot.primary.as_ref().map(|usage| {
            self.history.record(
                &Self::key(ticket.sequence, UsageWindow::Primary),
                usage.used,
                at.fixed_offset(),
            )
        });
        let secondary = snapshot.secondary.as_ref().map(|usage| {
            self.history.record(
                &Self::key(ticket.sequence, UsageWindow::Secondary),
                usage.used,
                at.fixed_offset(),
            )
        });
        Ok(Completion {
            observation,
            primary,
            secondary,
        })
    }

    /// Returns a copy for exactly one observation/window, or empty after eviction,
    /// removal, pruning, or when a handle belongs to a different store.
    pub fn points(&self, observation: &Observation, window: UsageWindow) -> Vec<UsagePoint> {
        if !Arc::ptr_eq(&self.marker, &observation.marker) {
            return Vec::new();
        }
        self.history
            .points(&Self::key(observation.sequence, window))
    }

    pub fn series_count(&self) -> usize {
        self.history.series_count()
    }
    pub fn total_samples(&self) -> usize {
        self.history.total_samples()
    }

    /// Invalidates in-flight work before removing both windows of this observation.
    pub fn remove(&mut self, observation: &Observation) -> usize {
        self.invalidate();
        if !Arc::ptr_eq(&self.marker, &observation.marker) {
            return 0;
        }
        [UsageWindow::Primary, UsageWindow::Secondary]
            .into_iter()
            .map(|window| {
                self.history
                    .remove(&Self::key(observation.sequence, window))
            })
            .sum()
    }

    /// Explicit retention only. The caller must supply a trusted wall time: a
    /// forward jump can irreversibly remove data. Also invalidates pending work.
    pub fn prune(&mut self, now: DateTime<Utc>) -> PruneResult {
        self.invalidate();
        self.history.prune(now.fixed_offset())
    }

    fn key(sequence: u64, window: UsageWindow) -> SeriesKey {
        SeriesKey::new("isolated", "unverified", &sequence.to_string(), window)
            .expect("internal components are nonempty and bounded")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_exhaustion_invalidates_pending_and_never_wraps() {
        let mut h = IsolatedHistory::new(1, Duration::days(1)).unwrap();
        h.next_sequence = u64::MAX - 1;
        let ticket = h.begin().unwrap();
        assert!(matches!(h.begin(), Err(BeginError::SequenceExhausted)));
        assert!(matches!(
            h.complete(
                ticket,
                &ProviderSnapshot::default(),
                DateTime::<Utc>::MIN_UTC
            ),
            Err(CompletionError::StaleOrForeignTicket)
        ));
        assert!(matches!(h.begin(), Err(BeginError::SequenceExhausted)));
        assert_eq!(h.total_samples(), 0);
    }
}

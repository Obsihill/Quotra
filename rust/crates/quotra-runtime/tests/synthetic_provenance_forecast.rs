//! Test-only model, not a Coordinator backend or a recipe for real identities.
//! Source/account labels below are fabricated enums; no provider or OS is consulted.
use chrono::{DateTime, Duration, TimeZone, Utc};
use quotra_core::{
    bounded_history::{BoundedHistory, RecordResult, SeriesKey},
    compute, ForecastResult, ForecastStatus, UsageWindow,
};
use std::sync::{mpsc, Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    A,
    B,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Account {
    A,
    B,
}
impl Source {
    fn key(self) -> &'static str {
        match self {
            Self::A => "synthetic-source-a",
            Self::B => "synthetic-source-b",
        }
    }
}
impl Account {
    fn key(self) -> &'static str {
        match self {
            Self::A => "synthetic-account-a",
            Self::B => "synthetic-account-b",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Provenance {
    source: Source,
    account: Account,
    epoch: u64,
}
struct Marker;
#[derive(Clone)]
struct Access {
    marker: Arc<Marker>,
    provenance: Provenance,
}
struct Ticket {
    access: Access,
    sequence: u64,
}
struct SyntheticObservation {
    provenance: Provenance,
    window: UsageWindow,
    at: DateTime<Utc>,
    used: f64,
}

// All methods are called under one external Mutex in the concurrency test. Real
// lifecycle events and identity binding would have to participate in that lock.
struct Model {
    marker: Arc<Marker>,
    epoch: u64,
    next: u64,
    current: Option<Provenance>,
    pending: Option<u64>,
    stopped: bool,
    history: BoundedHistory,
}
impl Model {
    fn new() -> Self {
        Self {
            marker: Arc::new(Marker),
            epoch: 0,
            next: 0,
            current: None,
            pending: None,
            stopped: false,
            history: BoundedHistory::new(2, 3, Duration::minutes(30)).unwrap(),
        }
    }
    fn key(p: Provenance, w: UsageWindow) -> SeriesKey {
        SeriesKey::new(
            p.source.key(),
            p.account.key(),
            &format!("synthetic-epoch-{}", p.epoch),
            w,
        )
        .unwrap()
    }
    fn clear_current(&mut self) {
        self.pending = None;
        if let Some(p) = self.current.take() {
            for w in [UsageWindow::Primary, UsageWindow::Secondary] {
                self.history.remove(&Self::key(p, w));
            }
        }
    }
    // Loss of synthetic identity invalidates pending work and both windows.
    // No provider-only fallback is permitted while identity is unknown. The
    // next known transition gets a new epoch even if the label is unchanged.
    fn identity_unknown(&mut self) {
        self.clear_current();
    }
    // All source, account, credential, and reset transitions must come here,
    // including changes away and back to exactly the same synthetic labels.
    fn transition(&mut self, source: Source, account: Account) -> Option<Access> {
        self.clear_current();
        if self.stopped {
            return None;
        }
        let Some(epoch) = self.epoch.checked_add(1) else {
            self.stopped = true;
            return None;
        };
        self.epoch = epoch;
        let provenance = Provenance {
            source,
            account,
            epoch,
        };
        self.current = Some(provenance);
        Some(Access {
            marker: self.marker.clone(),
            provenance,
        })
    }
    fn valid(&self, access: &Access) -> bool {
        !self.stopped
            && Arc::ptr_eq(&self.marker, &access.marker)
            && self.current == Some(access.provenance)
    }
    fn begin(&mut self, access: &Access) -> Option<Ticket> {
        if !self.valid(access) {
            return None;
        }
        self.pending = None;
        let Some(sequence) = self.next.checked_add(1) else {
            self.clear_current();
            self.stopped = true;
            return None;
        };
        self.next = sequence;
        self.pending = Some(sequence);
        Some(Ticket {
            access: access.clone(),
            sequence,
        })
    }
    fn complete(
        &mut self,
        ticket: Ticket,
        observation: SyntheticObservation,
        now: DateTime<Utc>,
    ) -> Option<RecordResult> {
        if !self.valid(&ticket.access) || self.pending != Some(ticket.sequence) {
            return None;
        }
        // A matched ticket is consumed even when the supplied provenance or time fails.
        self.pending = None;
        if observation.provenance != ticket.access.provenance
            || observation.at > now
            || now.signed_duration_since(observation.at) > Duration::minutes(15)
        {
            return None;
        }
        Some(self.history.record(
            &Self::key(observation.provenance, observation.window),
            observation.used,
            observation.at.fixed_offset(),
        ))
    }
    fn forecast(
        &self,
        access: &Access,
        window: UsageWindow,
        now: DateTime<Utc>,
    ) -> Option<ForecastResult> {
        if !self.valid(access) {
            return None;
        }
        let points = self.history.points(&Self::key(access.provenance, window));
        let last = points.last()?;
        if last.at > now || now.signed_duration_since(last.at) > Duration::minutes(15) {
            return None;
        }
        Some(compute(&points, last.used, now.fixed_offset(), None, None))
    }
    fn prune(&mut self, now: DateTime<Utc>) {
        self.pending = None;
        self.history.prune(now.fixed_offset());
    }
    fn remove(&mut self, access: &Access, window: UsageWindow) -> usize {
        self.pending = None;
        if !self.valid(access) {
            return 0;
        }
        self.history.remove(&Self::key(access.provenance, window))
    }
    fn stop(&mut self) {
        self.clear_current();
        self.stopped = true;
    }
}
fn time(minutes: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() + Duration::minutes(minutes)
}
fn observation(
    access: &Access,
    window: UsageWindow,
    minute: i64,
    used: f64,
) -> SyntheticObservation {
    SyntheticObservation {
        provenance: access.provenance,
        window,
        at: time(minute),
        used,
    }
}
fn record(
    m: &mut Model,
    access: &Access,
    window: UsageWindow,
    minute: i64,
    used: f64,
) -> Option<RecordResult> {
    let ticket = m.begin(access).unwrap();
    m.complete(
        ticket,
        observation(access, window, minute, used),
        time(minute),
    )
}
fn is_stored(result: Option<RecordResult>) -> bool {
    matches!(result, Some(RecordResult::Stored { .. }))
}

#[test]
fn unknown_identity_invalidates_only_its_synthetic_lifecycle() {
    // Fixed number of independent test models, not a production provider map.
    let mut a_model = Model::new();
    let mut b_model = Model::new();
    let a = a_model.transition(Source::A, Account::A).unwrap();
    let b = b_model.transition(Source::B, Account::B).unwrap();
    for (minute, used) in [(0, 0.2), (10, 0.3)] {
        assert!(is_stored(record(
            &mut a_model,
            &a,
            UsageWindow::Primary,
            minute,
            used
        )));
        assert!(is_stored(record(
            &mut b_model,
            &b,
            UsageWindow::Primary,
            minute,
            used
        )));
    }
    assert!(is_stored(record(
        &mut a_model,
        &a,
        UsageWindow::Secondary,
        10,
        0.5
    )));
    let pending_a = a_model.begin(&a).unwrap();
    let pending_b = b_model.begin(&b).unwrap();
    let stale_copy = a_model
        .forecast(&a, UsageWindow::Primary, time(10))
        .unwrap();

    a_model.identity_unknown();
    a_model.identity_unknown(); // repeated loss is harmless
    assert_eq!(a_model.history.total_samples(), 0);
    assert!(a_model.begin(&a).is_none());
    assert!(a_model
        .forecast(&a, UsageWindow::Primary, time(10))
        .is_none());
    assert!(a_model
        .complete(
            pending_a,
            observation(&a, UsageWindow::Primary, 10, 0.9),
            time(10)
        )
        .is_none());
    // An unrelated model retains its history and pending ticket.
    assert!(is_stored(b_model.complete(
        pending_b,
        observation(&b, UsageWindow::Secondary, 10, 0.8),
        time(10)
    )));
    assert_eq!(
        b_model
            .forecast(&b, UsageWindow::Primary, time(10))
            .unwrap()
            .sample_count,
        2
    );
    assert_eq!(b_model.history.total_samples(), 3);
    assert_eq!(stale_copy.sample_count, 2); // copies cannot be revoked

    let a_again = a_model.transition(Source::A, Account::A).unwrap();
    assert_ne!(a.provenance.epoch, a_again.provenance.epoch);
    assert!(a_model
        .forecast(&a_again, UsageWindow::Primary, time(10))
        .is_none());
    assert!(a_model
        .forecast(&a_again, UsageWindow::Secondary, time(10))
        .is_none());
    assert!(is_stored(record(
        &mut a_model,
        &a_again,
        UsageWindow::Primary,
        10,
        0.4
    )));
    assert!(a_model
        .forecast(&a, UsageWindow::Primary, time(10))
        .is_none());
    assert_eq!(a_model.history.series_count(), 1);
    assert_eq!(a_model.history.total_samples(), 1);
}

#[test]
fn synthetic_forecast_respects_epochs_accounts_sources_and_windows() {
    let mut m = Model::new();
    let a = m.transition(Source::A, Account::A).unwrap();
    assert!(is_stored(record(&mut m, &a, UsageWindow::Primary, 0, 0.2)));
    assert_eq!(
        m.forecast(&a, UsageWindow::Primary, time(0))
            .unwrap()
            .status,
        ForecastStatus::Collecting
    );
    assert!(m.forecast(&a, UsageWindow::Secondary, time(0)).is_none());
    assert!(is_stored(record(&mut m, &a, UsageWindow::Primary, 10, 0.3)));
    assert!(is_stored(record(
        &mut m,
        &a,
        UsageWindow::Secondary,
        10,
        0.7
    )));
    let result = m.forecast(&a, UsageWindow::Primary, time(10)).unwrap();
    assert_eq!(result.status, ForecastStatus::Depleting);
    assert_eq!(result.sample_count, 2);
    assert!((result.rate_per_hour - 0.6).abs() < 1e-9);
    assert_eq!(
        m.forecast(&a, UsageWindow::Secondary, time(10))
            .unwrap()
            .status,
        ForecastStatus::Collecting
    );
    assert!(m.forecast(&a, UsageWindow::Primary, time(26)).is_none());
    assert!(m.forecast(&a, UsageWindow::Primary, time(9)).is_none());
    // Source change, account change, reset, and A->B->A each create new epochs.
    let pending = m.begin(&a).unwrap();
    let b = m.transition(Source::B, Account::B).unwrap();
    assert!(m
        .complete(
            pending,
            observation(&a, UsageWindow::Primary, 11, 0.9),
            time(11)
        )
        .is_none());
    assert!(m.forecast(&a, UsageWindow::Primary, time(11)).is_none());
    assert!(m.forecast(&b, UsageWindow::Primary, time(11)).is_none());
    let a_again = m.transition(Source::A, Account::A).unwrap();
    assert_ne!(a_again.provenance.epoch, a.provenance.epoch);
    assert!(m
        .forecast(&a_again, UsageWindow::Primary, time(11))
        .is_none());
    assert!(is_stored(record(
        &mut m,
        &a_again,
        UsageWindow::Primary,
        11,
        0.4
    )));
    let account_change = m.transition(Source::A, Account::B).unwrap();
    assert!(m
        .forecast(&a_again, UsageWindow::Primary, time(11))
        .is_none());
    assert!(m
        .forecast(&account_change, UsageWindow::Primary, time(11))
        .is_none());
    let source_change = m.transition(Source::B, Account::B).unwrap();
    assert!(m
        .forecast(&account_change, UsageWindow::Primary, time(11))
        .is_none());
    assert!(m
        .forecast(&source_change, UsageWindow::Primary, time(11))
        .is_none());
    assert!(is_stored(record(
        &mut m,
        &source_change,
        UsageWindow::Primary,
        11,
        0.7
    )));
    let reset = m.transition(Source::B, Account::B).unwrap();
    assert!(m
        .forecast(&source_change, UsageWindow::Primary, time(11))
        .is_none());
    assert!(m.forecast(&reset, UsageWindow::Primary, time(11)).is_none());
    assert_eq!(m.history.total_samples(), 0);
    // Already-returned result is just a stale copy; it cannot be revoked.
    assert_eq!(result.sample_count, 2);
}

#[test]
fn synthetic_provenance_and_lifecycle_reject_wrong_foreign_and_stale_work() {
    let mut m = Model::new();
    let access = m.transition(Source::A, Account::A).unwrap();
    let mut other = Model::new();
    let foreign = other.transition(Source::A, Account::A).unwrap(); // same numeric epoch
    let foreign_ticket = other.begin(&foreign).unwrap();
    let valid = m.begin(&access).unwrap();
    assert!(m
        .complete(
            foreign_ticket,
            observation(&foreign, UsageWindow::Primary, 0, 0.8),
            time(0)
        )
        .is_none());
    assert!(is_stored(m.complete(
        valid,
        observation(&access, UsageWindow::Primary, 0, 0.2),
        time(0)
    )));
    for component in 0..3 {
        let ticket = m.begin(&access).unwrap();
        let mut forged = observation(&access, UsageWindow::Primary, 10, 0.9);
        match component {
            0 => forged.provenance.source = Source::B,
            1 => forged.provenance.account = Account::B,
            _ => forged.provenance.epoch += 1,
        }
        assert!(m.complete(ticket, forged, time(10)).is_none());
    }
    let old = m.begin(&access).unwrap();
    let newest = m.begin(&access).unwrap();
    assert!(m
        .complete(
            old,
            observation(&access, UsageWindow::Primary, 10, 0.9),
            time(10)
        )
        .is_none());
    assert!(is_stored(m.complete(
        newest,
        observation(&access, UsageWindow::Primary, 10, 0.3),
        time(10)
    )));
    assert_eq!(m.history.total_samples(), 2);
    let ticket = m.begin(&access).unwrap();
    m.stop();
    assert!(m
        .complete(
            ticket,
            observation(&access, UsageWindow::Primary, 20, 0.9),
            time(20)
        )
        .is_none());
    assert!(m
        .forecast(&access, UsageWindow::Primary, time(20))
        .is_none());
    assert!(m.begin(&access).is_none());
    assert!(m.transition(Source::A, Account::A).is_none());
    assert_eq!(m.history.total_samples(), 0);
}

#[test]
fn synthetic_time_prune_remove_capacity_and_exhaustion_fail_closed() {
    let mut m = Model::new();
    let a = m.transition(Source::A, Account::A).unwrap();
    let t = m.begin(&a).unwrap();
    assert!(m
        .complete(t, observation(&a, UsageWindow::Primary, 1, 0.1), time(0))
        .is_none());
    let t = m.begin(&a).unwrap();
    assert!(m
        .complete(t, observation(&a, UsageWindow::Primary, 0, 0.1), time(16))
        .is_none());
    assert_eq!(
        record(&mut m, &a, UsageWindow::Primary, 0, f64::NAN),
        Some(RecordResult::NonFinite)
    );
    for i in 0..4 {
        assert!(is_stored(record(
            &mut m,
            &a,
            UsageWindow::Primary,
            i * 10,
            0.1
        )));
    }
    assert_eq!(m.history.total_samples(), 3);
    assert_eq!(
        record(&mut m, &a, UsageWindow::Primary, 30, 0.8),
        Some(RecordResult::NonIncreasing)
    );
    let pending = m.begin(&a).unwrap();
    assert_eq!(m.remove(&a, UsageWindow::Primary), 3);
    assert!(m
        .complete(
            pending,
            observation(&a, UsageWindow::Primary, 40, 0.9),
            time(40)
        )
        .is_none());
    assert!(m.forecast(&a, UsageWindow::Primary, time(40)).is_none());
    assert!(is_stored(record(&mut m, &a, UsageWindow::Primary, 40, 0.2)));
    let pending = m.begin(&a).unwrap();
    m.prune(time(71));
    assert!(m
        .complete(
            pending,
            observation(&a, UsageWindow::Primary, 71, 0.8),
            time(71)
        )
        .is_none());
    assert_eq!(m.history.total_samples(), 0);
    assert!(m.forecast(&a, UsageWindow::Primary, time(71)).is_none());
    // Artificially reach the limits; no wrapped epoch or ticket can revive old work.
    m.epoch = u64::MAX;
    assert!(m.transition(Source::A, Account::A).is_none());
    assert!(m.stopped && m.current.is_none());
    let mut m = Model::new();
    let a = m.transition(Source::A, Account::A).unwrap();
    let pending = m.begin(&a).unwrap();
    m.next = u64::MAX;
    assert!(m.begin(&a).is_none());
    assert!(m
        .complete(
            pending,
            observation(&a, UsageWindow::Primary, 0, 0.9),
            time(0)
        )
        .is_none());
    assert!(m.stopped && m.current.is_none());
}

#[test]
fn blocked_synthetic_completion_cannot_cross_the_lifecycle_lock() {
    let model = Arc::new(Mutex::new(Model::new()));
    let (access, ticket) = {
        let mut m = model.lock().unwrap();
        let a = m.transition(Source::A, Account::A).unwrap();
        let t = m.begin(&a).unwrap();
        (a, t)
    };
    let (release, wait) = mpsc::channel();
    let worker_model = model.clone();
    let old_access = access.clone();
    let worker = std::thread::spawn(move || {
        wait.recv().unwrap();
        worker_model
            .lock()
            .unwrap()
            .complete(
                ticket,
                observation(&old_access, UsageWindow::Primary, 0, 0.9),
                time(0),
            )
            .is_none()
    });
    let fresh = {
        let mut m = model.lock().unwrap();
        m.transition(Source::B, Account::B).unwrap();
        m.transition(Source::A, Account::A).unwrap()
    };
    release.send(()).unwrap();
    assert!(worker.join().unwrap());
    let mut m = model.lock().unwrap();
    assert!(is_stored(record(
        &mut m,
        &fresh,
        UsageWindow::Primary,
        10,
        0.2
    )));
    assert!(m
        .forecast(&access, UsageWindow::Primary, time(10))
        .is_none());
    assert_eq!(
        m.forecast(&fresh, UsageWindow::Primary, time(10))
            .unwrap()
            .sample_count,
        1
    );
}

#[test]
fn long_synthetic_run_remains_bounded_and_never_revives_old_epochs() {
    let mut m = Model::new();
    let first = m.transition(Source::A, Account::A).unwrap();
    assert!(is_stored(record(
        &mut m,
        &first,
        UsageWindow::Primary,
        0,
        0.1
    )));
    for epoch in 0..70_000 {
        let account = if epoch % 2 == 0 {
            Account::A
        } else {
            Account::B
        };
        let access = m.transition(Source::A, account).unwrap();
        let minute = i64::from(epoch);
        assert!(is_stored(record(
            &mut m,
            &access,
            UsageWindow::Primary,
            minute,
            0.2
        )));
        assert!(is_stored(record(
            &mut m,
            &access,
            UsageWindow::Secondary,
            minute,
            0.3
        )));
        assert!(m.history.series_count() <= 2);
        assert!(m.history.total_samples() <= 6);
        assert!(m
            .forecast(&first, UsageWindow::Primary, time(minute))
            .is_none());
    }
    assert_eq!(m.history.series_count(), 2);
    assert_eq!(m.history.total_samples(), 2);
}

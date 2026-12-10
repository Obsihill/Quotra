//! Test-only in-memory crash/interleaving model, NOT a filesystem adapter.
//!
//! Each successful simulated durable mutation is atomic and survives `restart`.
//! The journal is private, authentic, exclusive to one transaction and cannot
//! tear; the target is a regular object. None of these assumptions is proven on
//! an OS. External actors can mutate the target at any explicit boundary. The
//! byte comparison is deliberately separate from replace: it is NOT a CAS.
use crate::{recover_pending, Error, PendingRefresh, PreparedRefresh};
use serde_json::{json, Value};

const OLD: &str = r#"{"claudeAiOauth":{"accessToken":"synthetic-old","refreshToken":"synthetic-refresh","expiresAt":1000},"settings":"old"}"#;
const RESPONSE: &str =
    r#"{"access_token":"synthetic-new","refresh_token":"synthetic-rotated","expires_in":3600}"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    None,
    Before,
    After,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Ready,
    Intent,
}
// No Debug: values contain synthetic secrets, just as a real journal would.
struct Journal {
    recovery: String,
    phase: Phase,
}
struct Disk {
    target: String,
    journal: Option<Journal>,
}
struct Prepared {
    expected: String,
    replacement: String,
}
struct Compared(Prepared);
struct Applied;
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    ExistingJournal,
    MissingJournal,
    NeedsReconciliation,
    Conflict,
    Invalid(Error),
    Indeterminate,
}

// Faults represent errors whose effect is unknown to the caller. Before/After
// is only known to the test scheduler, not to the transaction coordinator.
fn stage_journal(disk: &mut Disk, pending: &PendingRefresh, fault: Fault) -> Result<(), Stop> {
    if disk.journal.is_some() {
        return Err(Stop::ExistingJournal);
    }
    if fault != Fault::Before {
        disk.journal = Some(Journal {
            recovery: pending.recovery_json().expose().to_owned(),
            phase: Phase::Ready,
        });
    }
    if fault == Fault::None {
        Ok(())
    } else {
        Err(Stop::Indeterminate)
    }
}
fn prepare(disk: &Disk) -> Result<Prepared, Stop> {
    let journal = disk.journal.as_ref().ok_or(Stop::MissingJournal)?;
    if journal.phase != Phase::Ready {
        return Err(Stop::NeedsReconciliation);
    }
    let replacement = recover_pending(&disk.target, &journal.recovery).map_err(Stop::Invalid)?;
    Ok(Prepared {
        expected: disk.target.clone(),
        replacement: replacement.expose().to_owned(),
    })
}
// Persist intent *before* attempting replace. Once intent may have landed,
// restarting cannot distinguish a completed replace from one never attempted.
fn intent(disk: &mut Disk, fault: Fault) -> Result<(), Stop> {
    let journal = disk.journal.as_mut().ok_or(Stop::MissingJournal)?;
    if journal.phase != Phase::Ready {
        return Err(Stop::NeedsReconciliation);
    }
    if fault != Fault::Before {
        journal.phase = Phase::Intent;
    }
    if fault == Fault::None {
        Ok(())
    } else {
        Err(Stop::Indeterminate)
    }
}
fn compare(disk: &Disk, prepared: Prepared) -> Result<Compared, Stop> {
    match disk.journal.as_ref().map(|j| j.phase) {
        None => return Err(Stop::MissingJournal),
        Some(Phase::Ready) => return Err(Stop::NeedsReconciliation),
        Some(Phase::Intent) => (),
    }
    if disk.target != prepared.expected {
        return Err(Stop::Conflict);
    }
    Ok(Compared(prepared))
}
// The model assumes one atomic replacement operation, not conditional replace.
// No recheck can close the external-writer gap without a stronger primitive.
fn replace(disk: &mut Disk, compared: Compared, fault: Fault) -> Result<Applied, Stop> {
    if fault != Fault::Before {
        disk.target = compared.0.replacement;
    }
    if fault == Fault::None {
        Ok(Applied)
    } else {
        Err(Stop::Indeterminate)
    }
}
// Only a same-process observed success yields Applied. A crash/error loses it.
fn acknowledge(disk: &mut Disk, _applied: Applied, fault: Fault) -> Result<(), Stop> {
    if fault != Fault::Before {
        disk.journal = None;
    }
    if fault == Fault::None {
        Ok(())
    } else {
        Err(Stop::Indeterminate)
    }
}
fn pending() -> PendingRefresh {
    PreparedRefresh::prepare(OLD)
        .unwrap()
        .stage(RESPONSE, 2000)
        .unwrap()
}
fn disk() -> Disk {
    Disk {
        target: OLD.to_owned(),
        journal: None,
    }
}
fn value(disk: &Disk) -> Value {
    serde_json::from_str(&disk.target).unwrap()
}
fn changed_account() -> String {
    let mut v: Value = serde_json::from_str(OLD).unwrap();
    v["claudeAiOauth"]["accessToken"] = json!("synthetic-other");
    v.to_string()
}
// Restart discards all ephemeral Prepared, Compared, and Applied objects. The
// Disk value stands in for exactly the model's assumed durable state only.
fn restart(disk: Disk) -> Disk {
    disk
}

#[test]
fn happy_path_and_late_unrelated_change_before_preparation() {
    let mut d = disk();
    stage_journal(&mut d, &pending(), Fault::None).unwrap();
    let mut v = value(&d);
    v["settings"] = json!("synthetic-late-setting");
    d.target = v.to_string();
    let p = prepare(&d).unwrap();
    intent(&mut d, Fault::None).unwrap();
    let c = compare(&d, p).unwrap();
    let a = replace(&mut d, c, Fault::None).unwrap();
    assert_eq!(value(&d)["settings"], "synthetic-late-setting");
    assert_eq!(
        value(&d)["claudeAiOauth"]["refreshToken"],
        "synthetic-rotated"
    );
    acknowledge(&mut d, a, Fault::None).unwrap();
    assert!(d.journal.is_none());
}

#[test]
fn restart_at_each_boundary_conservatively_retains_or_acknowledges() {
    // Crash before journaling: a remotely rotated token can be irretrievably lost.
    let d = restart(disk());
    assert_eq!(prepare(&d).err(), Some(Stop::MissingJournal));
    // Once Ready is durable, recovery is permitted without another HTTP request.
    let mut d = disk();
    stage_journal(&mut d, &pending(), Fault::None).unwrap();
    let d = restart(d);
    let p = prepare(&d).unwrap();
    drop(p); // crash after preparing, before durable intent
    let mut d = restart(d);
    let p = prepare(&d).unwrap();
    intent(&mut d, Fault::None).unwrap();
    drop(p); // crash after intent, before compare or replace
    let d = restart(d);
    assert_eq!(prepare(&d).err(), Some(Stop::NeedsReconciliation));
    assert!(d.journal.is_some());
    assert_eq!(d.target, OLD);

    // Independently crash after compare, after replace, and after cleanup.
    for crash in 0..3 {
        let mut d = disk();
        stage_journal(&mut d, &pending(), Fault::None).unwrap();
        let p = prepare(&d).unwrap();
        intent(&mut d, Fault::None).unwrap();
        let c = compare(&d, p).unwrap();
        if crash == 0 {
            drop(c);
        } else {
            let a = replace(&mut d, c, Fault::None).unwrap();
            if crash == 2 {
                acknowledge(&mut d, a, Fault::None).unwrap();
            }
        }
        let d = restart(d);
        if crash == 2 {
            assert!(d.journal.is_none());
            assert_eq!(value(&d)["claudeAiOauth"]["accessToken"], "synthetic-new");
        } else {
            assert!(d.journal.is_some());
            assert_eq!(prepare(&d).err(), Some(Stop::NeedsReconciliation));
            assert_eq!(d.target == OLD, crash == 0);
        }
    }
}

#[test]
fn errors_before_or_after_each_durable_operation_are_indeterminate() {
    for fault in [Fault::Before, Fault::After] {
        let mut d = disk();
        assert_eq!(
            stage_journal(&mut d, &pending(), fault),
            Err(Stop::Indeterminate)
        );
        let d = restart(d);
        assert_eq!(d.journal.is_some(), fault == Fault::After);
        assert_eq!(d.target, OLD);

        let mut d = disk();
        stage_journal(&mut d, &pending(), Fault::None).unwrap();
        let p = prepare(&d).unwrap();
        assert_eq!(intent(&mut d, fault), Err(Stop::Indeterminate));
        drop(p);
        let d = restart(d);
        assert_eq!(
            d.journal.as_ref().unwrap().phase,
            if fault == Fault::Before {
                Phase::Ready
            } else {
                Phase::Intent
            }
        );
        assert!(d.journal.is_some());

        let mut d = disk();
        stage_journal(&mut d, &pending(), Fault::None).unwrap();
        let p = prepare(&d).unwrap();
        intent(&mut d, Fault::None).unwrap();
        let c = compare(&d, p).unwrap();
        assert_eq!(replace(&mut d, c, fault).err(), Some(Stop::Indeterminate));
        let d = restart(d);
        assert!(d.journal.is_some());
        assert_eq!(prepare(&d).err(), Some(Stop::NeedsReconciliation));
        assert_eq!(d.target == OLD, fault == Fault::Before);

        let mut d = disk();
        stage_journal(&mut d, &pending(), Fault::None).unwrap();
        let p = prepare(&d).unwrap();
        intent(&mut d, Fault::None).unwrap();
        let c = compare(&d, p).unwrap();
        let a = replace(&mut d, c, Fault::None).unwrap();
        assert_eq!(acknowledge(&mut d, a, fault), Err(Stop::Indeterminate));
        let d = restart(d);
        assert_eq!(d.journal.is_some(), fault == Fault::Before);
        assert_eq!(value(&d)["claudeAiOauth"]["accessToken"], "synthetic-new");
    }
}

#[test]
fn account_mismatch_corrupt_journal_and_existing_journal_never_get_discarded() {
    let mut d = disk();
    stage_journal(&mut d, &pending(), Fault::None).unwrap();
    assert_eq!(
        stage_journal(&mut d, &pending(), Fault::None),
        Err(Stop::ExistingJournal)
    );
    d.target = changed_account();
    assert_eq!(
        prepare(&d).err(),
        Some(Stop::Invalid(Error::AccountChanged))
    );
    assert!(d.journal.is_some());
    d.target = OLD.to_owned();
    d.journal.as_mut().unwrap().recovery = "synthetic-corrupt".to_owned();
    assert_eq!(
        prepare(&d).err(),
        Some(Stop::Invalid(Error::InvalidResponse))
    );
    assert_eq!(d.target, OLD);
    assert!(d.journal.is_some());
}

#[test]
fn restart_from_ready_completes_without_a_second_exchange() {
    let mut d = disk();
    stage_journal(&mut d, &pending(), Fault::None).unwrap();
    let mut d = restart(d);
    let p = prepare(&d).unwrap();
    intent(&mut d, Fault::None).unwrap();
    let c = compare(&d, p).unwrap();
    let a = replace(&mut d, c, Fault::None).unwrap();
    acknowledge(&mut d, a, Fault::None).unwrap();
    assert!(d.journal.is_none());
    assert_eq!(
        value(&d)["claudeAiOauth"]["refreshToken"],
        "synthetic-rotated"
    );
}

#[test]
fn unrelated_edit_after_preparation_also_conflicts() {
    let mut d = disk();
    stage_journal(&mut d, &pending(), Fault::None).unwrap();
    let p = prepare(&d).unwrap();
    intent(&mut d, Fault::None).unwrap();
    let mut edited = value(&d);
    edited["settings"] = json!("synthetic-intervening-setting");
    d.target = edited.to_string();
    assert_eq!(compare(&d, p).err(), Some(Stop::Conflict));
    assert_eq!(value(&d), edited);
    assert!(d.journal.is_some());
}

#[test]
fn changed_target_at_final_comparison_is_retained_not_overwritten() {
    let mut d = disk();
    stage_journal(&mut d, &pending(), Fault::None).unwrap();
    let p = prepare(&d).unwrap();
    intent(&mut d, Fault::None).unwrap();
    let changed = changed_account();
    d.target = changed.clone();
    assert_eq!(compare(&d, p).err(), Some(Stop::Conflict));
    assert_eq!(d.target, changed);
    assert!(d.journal.is_some());
    assert_eq!(prepare(&restart(d)).err(), Some(Stop::NeedsReconciliation));
}

#[test]
fn external_writer_after_comparison_can_be_clobbered() {
    let mut d = disk();
    stage_journal(&mut d, &pending(), Fault::None).unwrap();
    let p = prepare(&d).unwrap();
    intent(&mut d, Fault::None).unwrap();
    let c = compare(&d, p).unwrap();
    let external = changed_account();
    d.target = external.clone();
    let _a = replace(&mut d, c, Fault::None).unwrap();
    assert_ne!(d.target, external); // Explicit counterexample: not a CAS.
    assert!(d.journal.is_some());
}

#[test]
fn byte_identical_aba_is_invisible_to_the_comparison() {
    let mut d = disk();
    stage_journal(&mut d, &pending(), Fault::None).unwrap();
    let p = prepare(&d).unwrap();
    intent(&mut d, Fault::None).unwrap();
    d.target = changed_account(); // external A -> B
    assert_ne!(d.target, OLD);
    d.target = OLD.to_owned(); // external B -> A, bytes exactly restored
    let c = compare(&d, p).unwrap();
    let _a = replace(&mut d, c, Fault::None).unwrap();
    assert_eq!(value(&d)["claudeAiOauth"]["accessToken"], "synthetic-new");
    assert!(d.journal.is_some());
}

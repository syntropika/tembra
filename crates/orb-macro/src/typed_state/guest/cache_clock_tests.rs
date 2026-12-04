//! Checked clock overflow resets both indexes instead of wrapping or replaying operations.
use super::{bindings, runtime, setup};

#[test]
fn clock_overflow_on_a_hit_causes_one_cold_authoritative_read() {
    let _serial = setup(2);
    for owner in [1, 2] {
        bindings::with_owner(owner, runtime::snapshot);
    }
    runtime::force_clock(u64::MAX);
    assert_eq!(
        bindings::with_owner(1, runtime::snapshot),
        bindings::snapshot(1, 1, 100)
    );
    assert_eq!(bindings::counts(1), (2, 2));
    assert_eq!(runtime::owners(), [1]);
    bindings::with_owner(1, runtime::snapshot);
    assert_eq!(bindings::counts(1), (3, 2));
}

#[test]
fn clock_overflow_with_empty_indexes_accepts_a_fresh_snapshot() {
    let _serial = setup(1);
    runtime::force_clock(u64::MAX);
    assert_eq!(
        bindings::with_owner(1, runtime::snapshot),
        bindings::snapshot(1, 1, 100)
    );
    assert_eq!(runtime::owners(), [1]);
    assert_eq!(bindings::counts(1), (1, 1));
    assert!(runtime::bytes() <= runtime::BUDGET);
}

#[test]
fn an_authoritative_upsert_survives_clock_overflow_without_reusing_old_index_entries() {
    let _serial = setup(2);
    for owner in [1, 2] {
        bindings::with_owner(owner, runtime::snapshot);
    }
    runtime::force_clock(u64::MAX);
    bindings::set(1, 2, 111);
    assert_eq!(runtime::remember(bindings::snapshot(1, 2, 111)).amount, 111);
    assert_eq!(runtime::owners(), [1]);
    assert_eq!(bindings::with_owner(1, runtime::snapshot).value.amount, 111);
    assert_eq!(bindings::counts(1).1, 1);
}

#[test]
fn import_reentry_during_clock_overflow_preserves_both_authoritative_results() {
    let _serial = setup(2);
    for owner in [1, 2] {
        bindings::with_owner(owner, runtime::snapshot);
    }
    runtime::force_clock(u64::MAX);
    bindings::before_current(bindings::Hook::Visit(2));
    assert_eq!(
        bindings::with_owner(1, runtime::snapshot),
        bindings::snapshot(1, 1, 100)
    );
    assert_eq!(bindings::visits(), [bindings::snapshot(2, 1, 200)]);
    assert_eq!(runtime::owners(), [2, 1]);
    assert_eq!(bindings::counts(1).1, 2);
    assert_eq!(bindings::counts(2).1, 2);
}

#[test]
fn the_last_valid_stamp_remains_a_hit_and_only_the_following_access_resets() {
    let _serial = setup(1);
    bindings::with_owner(1, runtime::snapshot);
    runtime::force_clock(u64::MAX - 1);
    bindings::with_owner(1, runtime::snapshot);
    assert_eq!(bindings::counts(1).1, 1);
    bindings::with_owner(1, runtime::snapshot);
    assert_eq!(bindings::counts(1).1, 2);
    assert_eq!(runtime::owners(), [1]);
}

//! Check count and allocation bounds using the exact emitted runtime and real vector capacity.
use super::{bindings, runtime, setup};

#[test]
fn payload_pressure_evicts_lru_entries_before_reaching_the_owner_limit() {
    let _serial = setup(4);
    let capacity = runtime::BUDGET / 3;
    for owner in [1, 2] {
        runtime::remember(bindings::allocated_snapshot(
            owner,
            1,
            owner * 100,
            capacity,
        ));
    }
    bindings::with_owner(1, runtime::snapshot);
    runtime::remember(bindings::allocated_snapshot(3, 1, 300, capacity));
    assert_eq!(runtime::owners(), [1, 3]);
    assert!(runtime::bytes() <= runtime::BUDGET);
    assert!(runtime::owners().len() < runtime::LIMIT);

    runtime::remember(bindings::allocated_snapshot(
        4,
        1,
        400,
        runtime::BUDGET - capacity,
    ));
    assert_eq!(runtime::owners(), [4]);
    assert!(runtime::bytes() <= runtime::BUDGET);
}

#[test]
fn an_oversized_snapshot_is_kept_alone_and_a_new_owner_can_replace_it() {
    let _serial = setup(3);
    runtime::remember(bindings::snapshot(1, 1, 100));
    let oversized = bindings::allocated_snapshot(2, 1, 200, runtime::BUDGET + 1);
    let expected = runtime::footprint(&oversized);
    assert_eq!(runtime::remember(oversized).amount, 200);
    assert_eq!(runtime::owners(), [2]);
    assert_eq!(runtime::bytes(), expected);
    assert!(runtime::bytes() > runtime::BUDGET);
    assert_eq!(bindings::with_owner(2, runtime::snapshot).value.amount, 200);
    assert_eq!(bindings::counts(2).1, 0);

    runtime::remember(bindings::snapshot(3, 1, 300));
    assert_eq!(runtime::owners(), [3]);
    assert!(runtime::bytes() <= runtime::BUDGET);
}

#[test]
fn owner_replacement_updates_accounting_before_evicting_other_owners() {
    let _serial = setup(2);
    let first = bindings::allocated_snapshot(1, 1, 100, runtime::BUDGET / 3);
    let second = bindings::allocated_snapshot(2, 1, 200, runtime::BUDGET / 3);
    let second_bytes = runtime::footprint(&second);
    runtime::remember(first);
    runtime::remember(second);
    bindings::set(1, 2, 111);
    let replacement = bindings::snapshot(1, 2, 111);
    let replacement_bytes = runtime::footprint(&replacement);
    runtime::remember(replacement);
    assert_eq!(runtime::owners(), [2, 1]);
    assert_eq!(runtime::bytes(), second_bytes + replacement_bytes);
    assert_eq!(bindings::with_owner(2, runtime::snapshot).value.amount, 200);
    assert_eq!(bindings::counts(2).1, 0);
}

#[test]
fn a_revision_miss_releases_the_obsolete_payload_estimate() {
    let _serial = setup(2);
    runtime::remember(bindings::allocated_snapshot(1, 1, 100, runtime::BUDGET / 3));
    let second = bindings::allocated_snapshot(2, 1, 200, runtime::BUDGET / 3);
    let second_bytes = runtime::footprint(&second);
    runtime::remember(second);
    bindings::set(1, 2, 111);
    let refreshed = bindings::with_owner(1, runtime::snapshot);
    assert_eq!(
        runtime::bytes(),
        second_bytes + runtime::footprint(&refreshed)
    );
    assert_eq!(runtime::owners(), [2, 1]);
    assert_eq!(bindings::counts(1).1, 1);
}

#[test]
fn saturated_estimates_do_not_wrap_into_the_budget_or_leave_orphan_accounting() {
    let _serial = setup(3);
    runtime::remember_estimate(bindings::snapshot(1, 1, 100), usize::MAX);
    assert_eq!(runtime::owners(), [1]);
    assert_eq!(runtime::bytes(), usize::MAX);
    runtime::remember(bindings::snapshot(2, 1, 200));
    assert_eq!(runtime::owners(), [2]);
    assert!(runtime::bytes() <= runtime::BUDGET);

    runtime::remember_estimate(bindings::snapshot(3, 1, 300), usize::MAX);
    assert_eq!(runtime::owners(), [3]);
    bindings::set(3, 2, 333);
    bindings::with_owner(3, runtime::snapshot);
    assert_eq!(runtime::owners(), [3]);
    assert!(runtime::bytes() <= runtime::BUDGET);
}

#[test]
fn a_read_measures_the_retained_clone_instead_of_the_responses_spare_capacity() {
    let _serial = setup(1);
    let response = bindings::allocated_snapshot(1, 1, 100, runtime::BUDGET + 1);
    assert!(runtime::footprint(&response) > runtime::BUDGET);
    bindings::next_read(response);
    let returned = bindings::with_owner(1, runtime::snapshot);
    assert!(returned.value.payload.capacity() > runtime::BUDGET);
    assert_eq!(
        runtime::bytes(),
        ::core::mem::size_of::<bindings::Snapshot>()
    );
    assert_eq!(bindings::with_owner(1, runtime::snapshot).value.amount, 100);
    assert_eq!(bindings::counts(1).1, 1);
}

#[test]
fn reentrant_byte_eviction_preserves_the_outer_authoritative_reply() {
    let _serial = setup(2);
    let oversized = bindings::allocated_snapshot(2, 1, 200, runtime::BUDGET + 1);
    bindings::before_read(bindings::Hook::Remember(oversized));
    assert_eq!(
        bindings::with_owner(1, runtime::snapshot),
        bindings::snapshot(1, 1, 100)
    );
    assert_eq!(runtime::owners(), [1]);
    assert!(runtime::bytes() <= runtime::BUDGET);
}

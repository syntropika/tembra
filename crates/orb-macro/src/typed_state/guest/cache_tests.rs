//! Exercise the exact runtime emitted into generated components under synthetic imports.
#[path = "cache_test_bindings.rs"]
mod bindings;

#[path = "cache_budget_tests.rs"]
mod budget;

#[path = "cache_clock_tests.rs"]
mod clock;

use std::sync::{Mutex, MutexGuard};

// The emitted runtime is single-threaded. Serialize harness tests that share its static cache.
static SERIAL: Mutex<()> = Mutex::new(());

#[path = "cache_test_runtime.rs"]
mod runtime;

/// Reset the shared emitted runtime while excluding other test threads.
fn setup(owners: u64) -> MutexGuard<'static, ()> {
    let serial = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    runtime::reset();
    bindings::reset(owners);
    serial
}

#[test]
fn alternating_equal_revisions_hit_each_owner_and_still_check_current() {
    let _serial = setup(2);
    for _ in 0..33 {
        for owner in [1, 2] {
            let snapshot = bindings::with_owner(owner, runtime::snapshot);
            assert_eq!(snapshot, bindings::snapshot(owner, 1, owner * 100));
        }
    }
    assert_eq!(bindings::counts(1), (33, 1));
    assert_eq!(bindings::counts(2), (33, 1));
    assert_eq!(runtime::owners(), [1, 2]);
}

#[test]
fn a_revision_miss_refreshes_only_that_owner() {
    let _serial = setup(2);
    for owner in [1, 2] {
        bindings::with_owner(owner, runtime::snapshot);
    }
    bindings::set(1, 2, 101);
    assert_eq!(
        bindings::with_owner(1, runtime::snapshot),
        bindings::snapshot(1, 2, 101),
    );
    assert_eq!(
        bindings::with_owner(2, runtime::snapshot),
        bindings::snapshot(2, 1, 200),
    );
    assert_eq!(bindings::counts(1), (2, 2));
    assert_eq!(bindings::counts(2), (2, 1));
    assert_eq!(runtime::owners(), [1, 2]);
}

#[test]
fn exact_hits_promote_recency_and_only_the_oldest_owner_is_evicted() {
    let _serial = setup(runtime::LIMIT as u64 + 1);
    for owner in 1..=runtime::LIMIT as u64 {
        bindings::with_owner(owner, runtime::snapshot);
    }
    bindings::with_owner(1, runtime::snapshot);
    bindings::with_owner(runtime::LIMIT as u64 + 1, runtime::snapshot);
    let owners = runtime::owners();
    assert_eq!(owners.len(), runtime::LIMIT);
    assert!(!owners.contains(&2));
    assert_eq!(&owners[owners.len() - 2..], [1, runtime::LIMIT as u64 + 1]);

    bindings::with_owner(1, runtime::snapshot);
    assert_eq!(bindings::counts(1).1, 1);
    bindings::with_owner(2, runtime::snapshot);
    assert_eq!(bindings::counts(2).1, 2);
    assert_eq!(runtime::owners().len(), runtime::LIMIT);
}

#[test]
fn acknowledgments_upsert_their_actual_owner_without_losing_other_owners() {
    let _serial = setup(2);
    for owner in [1, 2] {
        bindings::with_owner(owner, runtime::snapshot);
    }
    bindings::set(1, 2, 111);
    let stored = bindings::snapshot(1, 2, 111);
    let retained = bindings::snapshot(1, 2, 111);
    assert_eq!(runtime::remember(stored).amount, 111);
    assert_eq!(runtime::remember(retained).amount, 111);
    assert_eq!(runtime::owners(), [2, 1]);

    assert_eq!(bindings::with_owner(1, runtime::snapshot).value.amount, 111);
    assert_eq!(bindings::with_owner(2, runtime::snapshot).value.amount, 200);
    assert_eq!(bindings::counts(1).1, 1);
    assert_eq!(bindings::counts(2).1, 1);
}

#[test]
fn read_uses_the_returned_revision_instead_of_the_earlier_cursor() {
    let _serial = setup(1);
    bindings::before_read(bindings::Hook::Advance {
        owner: 1,
        revision: 2,
        value: 123,
    });
    assert_eq!(
        bindings::with_owner(1, runtime::snapshot),
        bindings::snapshot(1, 2, 123),
    );
    assert_eq!(bindings::with_owner(1, runtime::snapshot).value.amount, 123);
    assert_eq!(bindings::counts(1), (2, 1));
}

#[test]
fn returned_owner_identity_is_not_replaced_by_the_query_owner() {
    let _serial = setup(2);
    bindings::next_read(bindings::snapshot(2, 1, 200));
    assert_eq!(
        bindings::with_owner(1, runtime::snapshot),
        bindings::snapshot(2, 1, 200),
    );
    assert_eq!(runtime::owners(), [2]);
    assert_eq!(bindings::with_owner(2, runtime::snapshot).value.amount, 200);
    assert_eq!(bindings::counts(2).1, 0);
    assert_eq!(bindings::with_owner(1, runtime::snapshot).value.amount, 100);
    assert_eq!(bindings::counts(1).1, 2);
}

#[test]
fn import_reentry_never_holds_a_cache_borrow_or_discards_a_nested_owner() {
    let _serial = setup(4);
    bindings::before_current(bindings::Hook::Visit(2));
    assert_eq!(bindings::with_owner(1, runtime::snapshot).cursor.owner, 1);
    bindings::before_read(bindings::Hook::Visit(3));
    assert_eq!(bindings::with_owner(4, runtime::snapshot).cursor.owner, 4);
    assert_eq!(
        bindings::visits(),
        [bindings::snapshot(2, 1, 200), bindings::snapshot(3, 1, 300)]
    );
    assert_eq!(runtime::owners(), [2, 1, 3, 4]);
    for owner in [2, 3] {
        assert_eq!(
            bindings::with_owner(owner, runtime::snapshot).cursor.owner,
            owner
        );
        assert_eq!(bindings::counts(owner).1, 1);
    }
}

#[test]
fn an_older_acknowledgment_returns_its_value_but_cannot_be_a_newer_cursor_hit() {
    let _serial = setup(1);
    bindings::set(1, 2, 222);
    bindings::with_owner(1, runtime::snapshot);
    assert_eq!(runtime::remember(bindings::snapshot(1, 1, 111)).amount, 111);
    assert_eq!(
        bindings::with_owner(1, runtime::snapshot),
        bindings::snapshot(1, 2, 222),
    );
    assert_eq!(bindings::counts(1), (2, 2));
    assert_eq!(runtime::owners(), [1]);
}

#[test]
fn a_sixty_four_owner_working_set_fits_when_payloads_fit_the_budget() {
    let _serial = setup(64);
    for _ in 0..2 {
        for owner in 1..=64 {
            assert_eq!(
                bindings::with_owner(owner, runtime::snapshot).cursor.owner,
                owner
            );
            assert!(runtime::owners().len() <= runtime::LIMIT);
        }
    }
    for owner in 1..=64 {
        assert_eq!(bindings::counts(owner), (2, 1));
    }
    assert_eq!(runtime::owners(), (1..=64).collect::<Vec<_>>());
    assert!(runtime::bytes() <= runtime::BUDGET);
}

#[test]
fn remembering_an_existing_owner_at_capacity_does_not_evict_another_owner() {
    let _serial = setup(runtime::LIMIT as u64);
    for owner in 1..=runtime::LIMIT as u64 {
        bindings::with_owner(owner, runtime::snapshot);
    }
    bindings::set(1, 2, 111);
    assert_eq!(runtime::remember(bindings::snapshot(1, 2, 111)).amount, 111);
    assert_eq!(runtime::owners().len(), runtime::LIMIT);
    for owner in 2..=runtime::LIMIT as u64 {
        assert_eq!(
            bindings::with_owner(owner, runtime::snapshot).cursor.owner,
            owner
        );
        assert_eq!(bindings::counts(owner).1, 1);
    }
    assert_eq!(bindings::with_owner(1, runtime::snapshot).value.amount, 111);
    assert_eq!(bindings::counts(1).1, 1);
}

#[test]
fn a_larger_working_set_still_obeys_the_owner_count_limit() {
    let owners = runtime::LIMIT as u64 + 64;
    let _serial = setup(owners);
    for _ in 0..2 {
        for owner in 1..=owners {
            assert_eq!(
                bindings::with_owner(owner, runtime::snapshot).cursor.owner,
                owner
            );
            assert!(runtime::owners().len() <= runtime::LIMIT);
            assert!(runtime::bytes() <= runtime::BUDGET);
        }
    }
    for owner in 1..=owners {
        assert_eq!(bindings::counts(owner), (2, 2));
    }
    let oldest = owners - runtime::LIMIT as u64 + 1;
    assert_eq!(runtime::owners(), (oldest..=owners).collect::<Vec<_>>());
}

#[test]
fn a_thousand_twenty_four_small_owners_fit_the_count_and_payload_bounds() {
    let _serial = setup(1024);
    assert_eq!(runtime::LIMIT, 1024);
    for _ in 0..2 {
        for owner in 1..=1024 {
            assert_eq!(
                bindings::with_owner(owner, runtime::snapshot).cursor.owner,
                owner
            );
        }
    }
    for owner in 1..=1024 {
        assert_eq!(bindings::counts(owner), (2, 1));
    }
    assert_eq!(runtime::owners(), (1..=1024).collect::<Vec<_>>());
    assert!(runtime::bytes() <= runtime::BUDGET);
}

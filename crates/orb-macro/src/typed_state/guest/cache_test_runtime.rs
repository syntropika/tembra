//! Include the exact emitted runtime with capacity-aware synthetic binding sizing.
use super::bindings;
use bindings::Value as Mirror;

/// Measure the actual allocated byte vector used by these synthetic binding mirrors.
fn snapshot_size(snapshot: &bindings::Snapshot) -> usize {
    assert!(borrow_available(), "a cache guard crossed snapshot sizing");
    ::core::mem::size_of::<bindings::Snapshot>().saturating_add(snapshot.value.payload.capacity())
}

include!("cache_runtime.rs");

pub(super) const LIMIT: usize = CAPACITY;
pub(super) const BUDGET: usize = PAYLOAD_BUDGET;

/// Inspect payload accounting without changing recency.
pub(super) fn bytes() -> usize {
    CACHE.0.borrow().bytes
}

/// Read the same footprint the emitted runtime stores beside a snapshot.
pub(super) fn footprint(snapshot: &bindings::Snapshot) -> usize {
    snapshot_size(snapshot)
}

/// Exercise defensive arithmetic at estimates that cannot be physically allocated in a test.
pub(super) fn remember_estimate(snapshot: bindings::Snapshot, bytes: usize) {
    CACHE.0.borrow_mut().remember(Entry {
        snapshot,
        bytes,
        stamp: 0,
    });
}

/// Reset the actual runtime between serialized test scenarios.
pub(super) fn reset() {
    *CACHE.0.borrow_mut() = Owners::new();
}

/// Inspect least-to-most-recent owner order without changing it.
pub(super) fn owners() -> Vec<u64> {
    assert_consistent();
    CACHE.0.borrow().recency.values().copied().collect()
}

/// Force the recency counter to its checked-overflow edge without changing index contents.
pub(super) fn force_clock(clock: u64) {
    CACHE.0.borrow_mut().clock = clock;
}

/// Check the two indexes and payload accounting after test operations.
pub(super) fn assert_consistent() {
    let owners = CACHE.0.borrow();
    assert_eq!(owners.entries.len(), owners.recency.len());
    assert!(owners.entries.len() <= CAPACITY);
    let mut bytes = 0usize;
    for (owner, entry) in &owners.entries {
        assert_eq!(owners.recency.get(&entry.stamp), Some(owner));
        assert_eq!(*owner, entry.snapshot.cursor.owner);
        bytes = bytes.saturating_add(entry.bytes);
    }
    assert_eq!(owners.bytes, bytes);
    assert!(owners.bytes <= PAYLOAD_BUDGET || owners.entries.len() == 1);
}

/// Verify that imports never run while a cache guard remains live.
pub(super) fn borrow_available() -> bool {
    CACHE.0.try_borrow_mut().is_ok()
}

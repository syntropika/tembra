extern crate alloc;

use ::core::cell::RefCell;
use alloc::collections::BTreeMap;

/// Bound index metadata independently of the number of objects a component serves.
const CAPACITY: usize = 1024;

/// Bound estimated retained payload storage, excluding allocator and cache index overhead.
const PAYLOAD_BUDGET: usize = 16 * 1024 * 1024;

/// Keep each authoritative mirror with its allocation estimate and recency stamp.
struct Entry {
    snapshot: bindings::Snapshot,
    bytes: usize,
    stamp: u64,
}

impl Entry {
    /// Measure the actual retained snapshot before borrowing cache storage.
    fn new(snapshot: bindings::Snapshot) -> Self {
        let bytes = snapshot_size(&snapshot);
        Self {
            snapshot,
            bytes,
            stamp: 0,
        }
    }
}

/// Keep owner and recency indexes together with their retained payload accounting.
struct Owners {
    entries: BTreeMap<u64, Entry>,
    recency: BTreeMap<u64, u64>,
    bytes: usize,
    clock: u64,
}

impl Owners {
    /// Start without allocating snapshot or index storage.
    const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            recency: BTreeMap::new(),
            bytes: 0,
            clock: 0,
        }
    }

    /// Reset both indexes when the finite recency clock cannot advance safely.
    fn next_stamp(&mut self) -> ::core::option::Option<u64> {
        match self.clock.checked_add(1) {
            ::core::option::Option::Some(stamp) => {
                self.clock = stamp;
                ::core::option::Option::Some(stamp)
            }
            ::core::option::Option::None => {
                self.entries.clear();
                self.recency.clear();
                self.bytes = 0;
                self.clock = 0;
                ::core::option::Option::None
            }
        }
    }

    /// Promote an exact cursor hit and discard an owner's obsolete revision.
    fn lookup(&mut self, cursor: &bindings::Cursor) -> ::core::option::Option<bindings::Snapshot> {
        let revision = self.entries.get(&cursor.owner)?.snapshot.cursor.revision;
        if revision != cursor.revision {
            self.remove(cursor.owner);
            return ::core::option::Option::None;
        }

        // Overflow only makes this a cold read; the host remains authoritative.
        let stamp = self.next_stamp()?;
        let entry = self.entries.get_mut(&cursor.owner)?;
        let _ = self.recency.remove(&entry.stamp);
        entry.stamp = stamp;
        let _ = self.recency.insert(stamp, cursor.owner);
        ::core::option::Option::Some(entry.snapshot.clone())
    }

    /// Upsert a measured snapshot and evict LRU entries until both bounds fit.
    fn remember(&mut self, mut entry: Entry) {
        let owner = entry.snapshot.cursor.owner;
        self.remove(owner);
        let stamp = match self.next_stamp() {
            ::core::option::Option::Some(stamp) => stamp,
            ::core::option::Option::None => {
                // The incoming snapshot is already authoritative, so it can start a fresh cache.
                self.clock = 1;
                1
            }
        };
        while !self.entries.is_empty()
            && (self.entries.len() >= CAPACITY
                || self.bytes.saturating_add(entry.bytes) > PAYLOAD_BUDGET)
        {
            let oldest = self
                .recency
                .first_key_value()
                .map(|(_, owner)| *owner)
                .expect("each cached owner has a recency entry");
            self.remove(oldest);
        }

        // One oversized snapshot remains usable alone, as in the original single-owner cache.
        entry.stamp = stamp;
        self.bytes = self.bytes.saturating_add(entry.bytes);
        let _ = self.entries.insert(owner, entry);
        let _ = self.recency.insert(stamp, owner);
    }

    /// Remove payload accounting and recency together with their owner entry.
    fn remove(&mut self, owner: u64) {
        if let ::core::option::Option::Some(entry) = self.entries.remove(&owner) {
            let _ = self.recency.remove(&entry.stamp);
            self.bytes = self.bytes.saturating_sub(entry.bytes);
        }
    }
}

/// Keep bounded generated mirrors for this state interface.
struct Slot(RefCell<Owners>);

// SAFETY: components execute one export at a time on one thread. RefCell checks reentrant
// access, and every cache borrow ends before a kernel import can reenter this module.
unsafe impl ::core::marker::Sync for Slot {}

static CACHE: Slot = Slot(RefCell::new(Owners::new()));

/// Read the current object snapshot, reusing only an acknowledged owner and revision.
pub(crate) fn snapshot() -> bindings::Snapshot {
    let cursor = bindings::current();
    let cached = {
        let mut owners = CACHE.0.borrow_mut();
        owners.lookup(&cursor)
    };
    if let ::core::option::Option::Some(snapshot) = cached {
        return snapshot;
    }

    let snapshot = bindings::read();
    let retained = Entry::new(snapshot.clone());
    CACHE.0.borrow_mut().remember(retained);
    snapshot
}

/// Remember a stored or retained acknowledgment and return that acknowledgment's value.
pub(crate) fn remember(snapshot: bindings::Snapshot) -> Mirror {
    let value = snapshot.value.clone();
    let retained = Entry::new(snapshot);
    CACHE.0.borrow_mut().remember(retained);
    value
}

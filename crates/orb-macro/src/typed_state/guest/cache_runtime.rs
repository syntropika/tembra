extern crate alloc;

use ::core::cell::RefCell;
use alloc::vec::Vec;

/// Bound retained mirrors independently of the number of objects a component serves.
const CAPACITY: usize = 16;

/// Retain one acknowledged snapshot per owner, ordered from least to most recently used.
struct Owners {
    snapshots: Vec<bindings::Snapshot>,
}

impl Owners {
    /// Start without allocating snapshot storage.
    const fn new() -> Self {
        Self {
            snapshots: Vec::new(),
        }
    }

    /// Promote an exact cursor hit and discard an owner's obsolete revision.
    fn lookup(&mut self, cursor: &bindings::Cursor) -> ::core::option::Option<bindings::Snapshot> {
        let index = self
            .snapshots
            .iter()
            .rposition(|snapshot| snapshot.cursor.owner == cursor.owner)?;
        let snapshot = self.snapshots.remove(index);
        if snapshot.cursor.revision != cursor.revision {
            return ::core::option::Option::None;
        }

        let retained = snapshot.clone();
        self.snapshots.push(snapshot);
        ::core::option::Option::Some(retained)
    }

    /// Upsert an authoritative snapshot and evict only the least recently used other owner.
    fn remember(&mut self, snapshot: bindings::Snapshot) {
        if let ::core::option::Option::Some(index) = self
            .snapshots
            .iter()
            .position(|retained| retained.cursor.owner == snapshot.cursor.owner)
        {
            let _ = self.snapshots.remove(index);
        } else if self.snapshots.len() == CAPACITY {
            let _ = self.snapshots.remove(0);
        }
        self.snapshots.push(snapshot);
    }
}

/// Keep a bounded set of generated mirrors for this state interface.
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
    CACHE.0.borrow_mut().remember(snapshot.clone());
    snapshot
}

/// Remember a stored or retained acknowledgment and return that acknowledgment's value.
pub(crate) fn remember(snapshot: bindings::Snapshot) -> Mirror {
    let value = snapshot.value.clone();
    CACHE.0.borrow_mut().remember(snapshot);
    value
}

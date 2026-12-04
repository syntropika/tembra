//! Synthetic imports execute the emitted cache runtime without duplicating its algorithm.
use std::cell::RefCell;
use std::collections::BTreeMap;

/// The cursor fields used by the real state interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cursor {
    pub(super) owner: u64,
    pub(super) revision: u64,
}

/// A generated mirror payload with an observable owner-specific value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Value {
    pub(super) amount: u64,
    pub(super) payload: Vec<u8>,
}

/// An authoritative response shaped like the real state import's result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(super) cursor: Cursor,
    pub(super) value: Value,
}

/// An import can visit another owner or advance a revision before it responds.
pub(super) enum Hook {
    Visit(u64),
    Remember(Snapshot),
    Advance {
        owner: u64,
        revision: u64,
        value: u64,
    },
}

#[derive(Default)]
struct Backend {
    active: u64,
    states: BTreeMap<u64, Snapshot>,
    current_calls: BTreeMap<u64, usize>,
    read_calls: BTreeMap<u64, usize>,
    before_current: Option<Hook>,
    before_read: Option<Hook>,
    next_read: Option<Snapshot>,
    visits: Vec<Snapshot>,
}

thread_local! {
    static BACKEND: RefCell<Backend> = RefCell::new(Backend::default());
}

/// Populate a fresh host while preserving the cache's separate test reset.
pub(super) fn reset(owners: u64) {
    let states = (1..=owners)
        .map(|owner| (owner, snapshot(owner, 1, owner * 100)))
        .collect();
    BACKEND.with(|backend| {
        *backend.borrow_mut() = Backend {
            active: 1,
            states,
            ..Backend::default()
        };
    });
}

/// Construct an authoritative acknowledgment for an explicit owner and revision.
pub(super) fn snapshot(owner: u64, revision: u64, value: u64) -> Snapshot {
    Snapshot {
        cursor: Cursor { owner, revision },
        value: Value {
            amount: value,
            payload: Vec::new(),
        },
    }
}

/// Allocate real spare vector storage without changing the snapshot's logical contents.
pub(super) fn allocated_snapshot(
    owner: u64,
    revision: u64,
    value: u64,
    capacity: usize,
) -> Snapshot {
    let mut snapshot = snapshot(owner, revision, value);
    snapshot.value.payload = Vec::with_capacity(capacity);
    snapshot
}

/// Change the host's authoritative state without touching the guest cache.
pub(super) fn set(owner: u64, revision: u64, value: u64) {
    BACKEND.with(|backend| {
        backend
            .borrow_mut()
            .states
            .insert(owner, snapshot(owner, revision, value));
    });
}

/// Restore the outer import's object after a nested call or an unwind.
struct Entered(u64);

impl Drop for Entered {
    fn drop(&mut self) {
        BACKEND.with(|backend| backend.borrow_mut().active = self.0);
    }
}

/// Run one operation under the selected object's authority.
pub(super) fn with_owner<T>(owner: u64, operation: impl FnOnce() -> T) -> T {
    let previous =
        BACKEND.with(|backend| std::mem::replace(&mut backend.borrow_mut().active, owner));
    let _entered = Entered(previous);
    operation()
}

/// Schedule one reentrant operation at the next current import.
pub(super) fn before_current(hook: Hook) {
    BACKEND.with(|backend| backend.borrow_mut().before_current = Some(hook));
}

/// Schedule one reentrant operation at the next read import.
pub(super) fn before_read(hook: Hook) {
    BACKEND.with(|backend| backend.borrow_mut().before_read = Some(hook));
}

/// Return an explicit response to test that cache keys use the returned cursor.
pub(super) fn next_read(snapshot: Snapshot) {
    BACKEND.with(|backend| backend.borrow_mut().next_read = Some(snapshot));
}

/// Read import counts without performing another state operation.
pub(super) fn counts(owner: u64) -> (usize, usize) {
    BACKEND.with(|backend| {
        let backend = backend.borrow();
        (
            *backend.current_calls.get(&owner).unwrap_or(&0),
            *backend.read_calls.get(&owner).unwrap_or(&0),
        )
    })
}

/// Take nested results to verify that reentry preserved their own identities.
pub(super) fn visits() -> Vec<Snapshot> {
    BACKEND.with(|backend| std::mem::take(&mut backend.borrow_mut().visits))
}

/// Execute hooks outside both the synthetic host borrow and the guest cache borrow.
fn run(hook: Option<Hook>) {
    match hook {
        Some(Hook::Visit(owner)) => {
            let snapshot = with_owner(owner, super::runtime::snapshot);
            BACKEND.with(|backend| backend.borrow_mut().visits.push(snapshot));
        }
        Some(Hook::Remember(snapshot)) => {
            let _ = super::runtime::remember(snapshot);
        }
        Some(Hook::Advance {
            owner,
            revision,
            value,
        }) => set(owner, revision, value),
        None => {}
    }
}

/// Observe the host cursor while allowing a nested import before the response.
pub(super) fn current() -> Cursor {
    assert!(
        super::runtime::borrow_available(),
        "a cache borrow crossed current()"
    );
    let hook = BACKEND.with(|backend| {
        let mut backend = backend.borrow_mut();
        let owner = backend.active;
        *backend.current_calls.entry(owner).or_default() += 1;
        backend.before_current.take()
    });
    run(hook);
    BACKEND.with(|backend| {
        let backend = backend.borrow();
        backend.states[&backend.active].cursor
    })
}

/// Read the host snapshot after any configured revision change or reentrant call.
pub(super) fn read() -> Snapshot {
    assert!(
        super::runtime::borrow_available(),
        "a cache borrow crossed read()"
    );
    let hook = BACKEND.with(|backend| {
        let mut backend = backend.borrow_mut();
        let owner = backend.active;
        *backend.read_calls.entry(owner).or_default() += 1;
        backend.before_read.take()
    });
    run(hook);
    BACKEND.with(|backend| {
        let mut backend = backend.borrow_mut();
        backend
            .next_read
            .take()
            .unwrap_or_else(|| backend.states[&backend.active].clone())
    })
}

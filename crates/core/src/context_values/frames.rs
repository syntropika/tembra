//! Immutable frames retained by their creating operation and live consumers.

use super::{ContextContract, ContextValue, invalid};
use crate::{Code, Error, Host, Id, Reason, Result};
use std::{cell::Cell, rc::Rc, time::Instant};

/// Allow up to 64 bindings and private frames on a branch to bound ancestry lookup cost.
/// This is the kernel's original context-frame depth limit.
const MAX_DEPTH: usize = 64;

/// Allow 64 full-depth branches' worth of live frames per root to bound retained metadata.
const MAX_ROOT_FRAMES: usize = 4096;

pub(crate) struct ContextFrame {
    pub root: Id,
    pub parent: Id,
    pub depth: usize,
    references: usize,
    pub value: FrameValue,
}

/// Application metadata and private execution ancestry share the same retained frame lifetime.
pub(crate) enum FrameValue {
    Binding(ContextContract, ContextValue),
    Execution(Id),
    Deadline(ContextDeadline),
}

/// A monotonic deadline that can be scoped to RPC stream opening.
#[doc(hidden)]
#[derive(Clone)]
pub struct ContextDeadline {
    at: Instant,
    opening: Option<Rc<Cell<bool>>>,
}

impl ContextDeadline {
    /// Read the deadline while its phase still applies.
    pub fn active(&self) -> Option<Instant> {
        self.opening
            .as_ref()
            .is_none_or(|opening| opening.get())
            .then_some(self.at)
    }
}

impl crate::host::Inner {
    /// Append an immutable frame within the per-branch and per-root budgets.
    fn push_frame(
        &mut self,
        root: Id,
        parent: Id,
        call: Option<Id>,
        value: FrameValue,
    ) -> Result<Id> {
        let parent_depth = if parent == 0 {
            0
        } else {
            self.context_frames
                .get(&parent)
                .ok_or_else(|| invalid("context parent has ended"))?
                .depth
        };
        let depth = parent_depth + 1;
        let root_record = self
            .roots
            .get(&root)
            .ok_or_else(|| invalid("context root has ended"))?;
        if depth > MAX_DEPTH || root_record.contexts.len() >= MAX_ROOT_FRAMES {
            return Err(Error::new(
                Code::Exhausted,
                Reason::Context,
                "context depth or frame limit reached",
            ));
        }
        let id = self.id()?;
        if parent != 0 {
            self.context_frames
                .get_mut(&parent)
                .ok_or_else(|| invalid("context parent has ended"))?
                .references += 1;
        }
        if let Some(call) = call {
            self.call_contexts.entry(call).or_default().push(id);
        }
        self.context_frames.insert(
            id,
            ContextFrame {
                root,
                parent,
                depth,
                references: 1,
                value,
            },
        );
        self.roots
            .get_mut(&root)
            .ok_or_else(|| invalid("context root has ended"))?
            .contexts
            .insert(id);
        self.context_peak = self.context_peak.max(self.context_frames.len());
        Ok(id)
    }

    /// Retain a nonempty frame for a call or child frame.
    pub(crate) fn retain_frame(&mut self, frame: Id) -> Result<()> {
        if frame != 0 {
            self.context_frames
                .get_mut(&frame)
                .ok_or_else(|| invalid("context frame has expired"))?
                .references += 1;
        }
        Ok(())
    }

    /// Return opaque leases for destruction after the kernel borrow is released.
    pub(crate) fn release_frame(
        &mut self,
        mut id: Id,
        leases: &mut Vec<crate::OpaqueContextValue>,
    ) {
        while let Some(frame) = self.context_frames.get_mut(&id) {
            frame.references -= 1;
            if frame.references != 0 {
                break;
            }
            let Some(frame) = self.context_frames.remove(&id) else {
                break;
            };
            if let Some(root) = self.roots.get_mut(&frame.root) {
                root.contexts.remove(&id);
            }
            if let FrameValue::Binding(_, ContextValue::Opaque(lease)) = frame.value {
                leases.push(lease);
            }
            id = frame.parent;
        }
    }

    /// Require a frame owned by this root, or the empty frame.
    pub(crate) fn check_frame(&self, root: Id, frame: Id) -> Result<()> {
        if frame != 0
            && self
                .context_frames
                .get(&frame)
                .is_none_or(|value| value.root != root)
        {
            return Err(invalid(
                "context frame belongs to another root or has expired",
            ));
        }
        Ok(())
    }

    /// Find a private value in the validated frame's ancestry.
    fn find_frame<T>(&self, mut frame: Id, find: impl Fn(&FrameValue) -> Option<T>) -> Option<T> {
        while let Some(node) = self.context_frames.get(&frame) {
            if let Some(value) = find(&node.value) {
                return Some(value);
            }
            frame = node.parent;
        }
        None
    }

    /// Refuse a wait or call into a revision already on this execution chain.
    fn check_reentry(&self, frame: Id, orb: Id) -> Result<()> {
        if self
            .find_frame(frame, |value| match value {
                FrameValue::Execution(id) if *id == orb => Some(()),
                _ => None,
            })
            .is_some()
        {
            return Err(invalid(
                "causal reentry into the same interpreter is unsupported",
            ));
        }
        Ok(())
    }
}

impl Host {
    /// Derive a frame retained by its creator and admitted consumers.
    pub fn derive_context(
        &self,
        root: Id,
        parent: Id,
        call: Option<Id>,
        key: ContextContract,
        value: ContextValue,
    ) -> Result<Id> {
        let mut inner = self.inner.borrow_mut();
        inner.check_root(root)?;
        inner.check_frame(root, parent)?;
        if call.is_some_and(|id| inner.calls.get(&id).is_none_or(|value| value.root != root)) {
            return Err(invalid("originating invocation has ended"));
        }
        if let Some(call) = call {
            inner.check_uncancelled(call)?;
        }
        if key.name.is_empty()
            || key.name.len() > 256
            || key.version == 0
            || key.kind != value.kind()
            || matches!(&value, ContextValue::Text(value) if value.len() > 4096)
            || matches!(&value, ContextValue::Integer(value) if !(-9_007_199_254_740_991..=9_007_199_254_740_991).contains(value))
        {
            return Err(invalid("invalid context contract or value"));
        }
        let identity = (key.name.clone(), key.version);
        if inner
            .context_contracts
            .get(&identity)
            .is_some_and(|kind| *kind != key.kind)
        {
            return Err(invalid("incompatible context key contract"));
        }
        if !inner.context_contracts.contains_key(&identity) && inner.context_contracts.len() >= 1024
        {
            return Err(Error::new(
                Code::Exhausted,
                Reason::Context,
                "context key limit reached",
            ));
        }
        let kind = key.kind;
        let id = inner.push_frame(root, parent, call, FrameValue::Binding(key, value))?;
        inner.context_contracts.insert(identity, kind);
        Ok(id)
    }

    /// Enter the actual isolated revision admitted by this invocation, without application keys.
    /// The realm is derived by the kernel; callers cannot select another heap's identity.
    pub fn enter_execution(&self, call: Id, parent: Id) -> Result<Id> {
        let mut inner = self.inner.borrow_mut();
        let invocation = inner
            .calls
            .get(&call)
            .ok_or_else(|| invalid("originating invocation has ended"))?;
        let root = invocation.root;
        let realm = invocation.orb;
        inner.check_uncancelled(call)?;
        inner.check_root(root)?;
        inner.check_frame(root, parent)?;
        if !inner
            .orbs
            .get(&realm)
            .is_some_and(|orb| orb.declaration.isolated)
        {
            return Err(invalid("execution requires an isolated revision"));
        }
        inner.check_reentry(parent, realm)?;
        inner.push_frame(root, parent, Some(call), FrameValue::Execution(realm))
    }

    /// Refuse a factory readiness wait on a revision in the caller's execution ancestry.
    #[doc(hidden)]
    pub fn check_factory_reentry(&self, root: Id, frame: Id, object: Id) -> Result<()> {
        let inner = self.inner.borrow();
        inner.check_root(root)?;
        inner.check_frame(root, frame)?;
        if let Some(record) = inner.objects.get(&object)
            && record.phase == crate::Status::Loading
        {
            inner.check_reentry(frame, record.orb)?;
        }
        Ok(())
    }

    /// Retain the earlier monotonic deadline for this context and its descendants.
    #[doc(hidden)]
    pub fn derive_deadline(
        &self,
        root: Id,
        parent: Id,
        call: Option<Id>,
        deadline: Instant,
        opening: Option<Rc<Cell<bool>>>,
    ) -> Result<(Id, ContextDeadline)> {
        if let Some(inherited) = self.context_deadline(root, parent)?
            && inherited.at <= deadline
        {
            return Ok((parent, inherited));
        }
        let mut inner = self.inner.borrow_mut();
        if let Some(call) = call {
            inner.check_uncancelled(call)?;
            if inner
                .calls
                .get(&call)
                .is_none_or(|value| value.root != root)
            {
                return Err(invalid("originating invocation has ended"));
            }
        }
        let deadline = ContextDeadline {
            at: deadline,
            opening,
        };
        let frame = inner.push_frame(root, parent, call, FrameValue::Deadline(deadline.clone()))?;
        Ok((frame, deadline))
    }

    /// Read the nearest deadline while its context remains valid.
    #[doc(hidden)]
    pub fn context_deadline(&self, root: Id, frame: Id) -> Result<Option<ContextDeadline>> {
        let inner = self.inner.borrow();
        inner.check_root(root)?;
        inner.check_frame(root, frame)?;
        Ok(inner.find_frame(frame, |value| match value {
            FrameValue::Deadline(deadline) if deadline.active().is_some() => Some(deadline.clone()),
            _ => None,
        }))
    }

    /// Read the nearest binding and refuse a mismatched contract.
    pub fn context_value(
        &self,
        root: Id,
        mut frame: Id,
        key: &ContextContract,
    ) -> Result<Option<ContextValue>> {
        let inner = self.inner.borrow();
        inner.check_root(root)?;
        inner.check_frame(root, frame)?;
        while frame != 0 {
            let node = inner
                .context_frames
                .get(&frame)
                .ok_or_else(|| invalid("context frame has ended"))?;
            if let FrameValue::Binding(contract, value) = &node.value
                && contract.name == key.name
                && contract.version == key.version
            {
                if contract.kind != key.kind {
                    return Err(invalid("incompatible context key contract"));
                }
                return Ok(Some(value.clone()));
            }
            frame = node.parent;
        }
        Ok(None)
    }

    /// Read live frames, peak frames and retained key contracts.
    pub fn context_stats(&self) -> (usize, usize, usize) {
        let inner = self.inner.borrow();
        (
            inner.context_frames.len(),
            inner.context_peak,
            inner.context_contracts.len(),
        )
    }
}

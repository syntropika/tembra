//! Object state handles. Each change is checked before the kernel adopts its identity.
use crate::{Context, Error, Host, Readable, Result, StateContract, WitState, core};
use std::{marker::PhantomData, rc::Rc};

type Validator<T> = Rc<dyn Fn(&T) -> Result<()>>;

/// The handle of one object's WIT state. Clone it into the tasks of that object.
///
/// Only an invocation on the owning object changes the state: a method call of the object, or an
/// operation that [`crate::TaskScope::root`] starts for a task the object declared. The handle
/// keeps no authority of its own. Each change checks the context it gets.
pub struct State<T> {
    host: Host,
    object: core::Id,
    contract: Rc<StateContract>,
    marker: PhantomData<T>,
}

impl<T> Clone for State<T> {
    /// Share the same state owner without copying its value.
    fn clone(&self) -> Self {
        Self {
            host: self.host.clone(),
            object: self.object,
            contract: self.contract.clone(),
            marker: PhantomData,
        }
    }
}

impl<T: WitState> State<T> {
    /// Store `initial` as the state of a new object. On reload, keep the retained value, check it
    /// against the contract and the owner's rule, and drop `initial` without checks.
    pub(crate) fn declare(
        host: Host,
        object: core::Id,
        initial: T,
        contract: Rc<StateContract>,
    ) -> Result<Self> {
        let kernel = host.kernel();
        if let Ok(snapshot) = kernel.snapshot(object) {
            kernel.check_state_schema(object, Some(contract.schema()))?;
            if snapshot.version != contract.version() {
                return Err(Error::invalid(
                    core::Reason::StateVersion,
                    "native state version changes require a migration adapter",
                ));
            }
            let retained = host.wit_value::<T>(snapshot.value)?;
            check_shape(retained.as_ref(), &contract)?;
            retained.validate(&contract)?;
        } else {
            let mut initial = initial;
            initial.normalize(&contract)?;
            check_shape(&initial, &contract)?;
            initial.validate(&contract)?;
            let value = host.store_wit(initial, &contract)?;
            if let Err(error) = kernel.initialize_state_with_schema(
                object,
                value,
                contract.version(),
                Some(contract.schema().to_owned()),
            ) {
                host.drop_value(value);
                return Err(error);
            }
        }
        Ok(Self {
            host,
            object,
            contract,
            marker: PhantomData,
        })
    }

    /// Bind a handle to the state of an object that already declared it.
    pub(crate) fn bound(host: Host, object: core::Id, contract: Rc<StateContract>) -> Self {
        Self {
            host,
            object,
            contract,
            marker: PhantomData,
        }
    }

    /// Read the kernel identity owning this state.
    pub fn owner(&self) -> core::Id {
        self.object
    }

    /// Read the kernel revision and data version. Answer `gone/state` after the object goes.
    pub fn snapshot(&self) -> Result<core::Snapshot> {
        self.host.kernel().snapshot(self.object)
    }

    /// Read the contract that checks this state.
    pub fn contract(&self) -> &StateContract {
        &self.contract
    }

    /// Read the current value. A value of this Rust type is returned without a copy.
    pub fn read(&self) -> Result<Rc<T>> {
        self.host.wit_value(self.snapshot()?.value)
    }

    /// Read or observe the values of this state.
    pub fn readable(&self) -> Readable<T> {
        Readable::wit(self.host.clone(), self.object, None)
    }

    /// Check the retained value again when the kernel prepares a replacement.
    pub(crate) fn validate_current(&self) -> Result<()> {
        let retained = self.read()?;
        check_shape(retained.as_ref(), &self.contract)?;
        retained.validate(&self.contract)
    }

    /// Change a copy of the current value, check it and adopt it.
    ///
    /// `context` must run an invocation on the owning object, or the update fails with
    /// `forbidden/state_owner` before `change` runs. A cancelled context fails with `cancelled`.
    /// A refused candidate fails with `invalid/state` or `invalid/state_validation`. A failure
    /// keeps the previous value. When reentrant code adopts a value while `change` runs, the
    /// update returns that retained value and does not run `change` again.
    pub fn update(&self, context: &Context, change: impl FnOnce(&mut T)) -> Result<Rc<T>> {
        self.adopt(context, None, |current| {
            let mut next = current.duplicate();
            change(&mut next);
            Ok(next)
        })
    }

    /// As [`State::update`], but refuse with `conflict/state_revision` a value whose revision is
    /// not `expected_revision`, before or after `change` runs.
    pub fn update_at(
        &self,
        context: &Context,
        expected_revision: u64,
        change: impl FnOnce(&mut T),
    ) -> Result<Rc<T>> {
        self.adopt(context, Some(expected_revision), |current| {
            let mut next = current.duplicate();
            change(&mut next);
            Ok(next)
        })
    }

    /// As [`State::update_at`], but build the candidate from the current value. Adapters use it
    /// to apply a patch without a copy of the whole value.
    pub fn replace_at(
        &self,
        context: &Context,
        expected_revision: u64,
        change: impl FnOnce(&T) -> Result<T>,
    ) -> Result<Rc<T>> {
        self.adopt(context, Some(expected_revision), change)
    }

    /// Run `change` once on the current value, check the candidate and adopt it at the revision
    /// it read.
    fn adopt(
        &self,
        context: &Context,
        expected_revision: Option<u64>,
        change: impl FnOnce(&T) -> Result<T>,
    ) -> Result<Rc<T>> {
        let call = owner_call(&self.host, self.object, context)?;
        context.check()?;
        let previous = self.snapshot()?;
        if expected_revision.is_some_and(|expected| previous.revision != expected) {
            return Err(revision_changed());
        }
        let current = self.host.wit_value::<T>(previous.value)?;
        let candidate = change(&current).and_then(|mut candidate| {
            candidate.normalize(&self.contract)?;
            check_shape(&candidate, &self.contract)?;
            candidate.validate(&self.contract)?;
            Ok(candidate)
        });
        context.check()?;
        let value = self.host.store_wit(candidate?, &self.contract)?;
        if let Err(error) =
            self.host
                .kernel()
                .adopt_state(call, self.object, previous.revision, value)
        {
            self.host.drop_value(value);
            if expected_revision.is_none()
                && error.code == core::Code::Conflict
                && error.reason == core::Reason::StateRevision.as_str()
            {
                return self.read();
            }
            return Err(error);
        }
        let result = self.host.value(value);
        self.host.publish_state(self.object);
        self.host.flush();
        result
    }
}

/// Check encoders that do not derive their shape from the service's WIT schema.
fn check_shape<T: WitState>(value: &T, contract: &StateContract) -> Result<()> {
    if !T::CHECKED_SHAPE {
        contract.validate(&value.encode()?)?;
    }
    Ok(())
}

/// State that only its owner's handle reads. Its owner's rule checks each value.
pub struct InternalState<T> {
    host: Host,
    object: core::Id,
    validate: Validator<T>,
    marker: PhantomData<T>,
}

impl<T> Clone for InternalState<T> {
    /// Share the same state owner without copying its value.
    fn clone(&self) -> Self {
        Self {
            host: self.host.clone(),
            object: self.object,
            validate: self.validate.clone(),
            marker: PhantomData,
        }
    }
}

impl<T: 'static> InternalState<T> {
    /// Store `initial` as the state of a new object, or check the value a reload keeps.
    pub(crate) fn new(
        host: Host,
        object: core::Id,
        initial: T,
        version: u32,
        validate: impl Fn(&T) -> Result<()> + 'static,
    ) -> Result<Self> {
        validate(&initial)?;
        let kernel = host.kernel();
        if let Ok(snapshot) = kernel.snapshot(object) {
            kernel.check_state_schema(object, None)?;
            if snapshot.version != version {
                return Err(Error::invalid(
                    core::Reason::StateVersion,
                    "native state version changes require a migration adapter",
                ));
            }
            validate(host.value::<T>(snapshot.value)?.as_ref())?;
        } else {
            let value = host.store(initial)?;
            if let Err(error) = kernel.initialize_state(object, value, version) {
                host.drop_value(value);
                return Err(error);
            }
        }
        Ok(Self {
            host,
            object,
            validate: Rc::new(validate),
            marker: PhantomData,
        })
    }

    /// Read the kernel identity owning this state.
    pub fn owner(&self) -> core::Id {
        self.object
    }

    /// Read the value identified by the current snapshot.
    pub fn read(&self) -> Result<Rc<T>> {
        self.host.value(self.snapshot()?.value)
    }

    /// Read the kernel revision and data version without exposing a mutable value.
    pub fn snapshot(&self) -> Result<core::Snapshot> {
        self.host.kernel().snapshot(self.object)
    }

    /// Read or observe the values of this state.
    pub fn readable(&self) -> Readable<T> {
        Readable::new(self.host.clone(), self.object, None)
    }

    /// Check the retained value again when the kernel prepares a replacement.
    pub(crate) fn validate_current(&self) -> Result<()> {
        (self.validate)(self.read()?.as_ref())
    }

    /// Adopt the value that `change` builds. Failure leaves the snapshot unchanged. A candidate
    /// based on an obsolete revision is refused.
    pub fn update(&self, context: &Context, change: impl FnOnce(&T) -> Result<T>) -> Result<Rc<T>> {
        self.update_checked(context, None, change)
    }

    /// Refuse a stale candidate before invoking its change closure.
    pub fn update_at(
        &self,
        context: &Context,
        expected_revision: u64,
        change: impl FnOnce(&T) -> Result<T>,
    ) -> Result<Rc<T>> {
        self.update_checked(context, Some(expected_revision), change)
    }

    /// Check the owner and the revision, run `change`, check the candidate and adopt it.
    fn update_checked(
        &self,
        context: &Context,
        expected_revision: Option<u64>,
        change: impl FnOnce(&T) -> Result<T>,
    ) -> Result<Rc<T>> {
        let call = owner_call(&self.host, self.object, context)?;
        context.check()?;
        let previous = self.snapshot()?;
        if expected_revision.is_some_and(|expected| previous.revision != expected) {
            return Err(revision_changed());
        }
        let current = self.host.value::<T>(previous.value)?;
        let candidate = change(&current)?;
        (self.validate)(&candidate)?;
        context.check()?;
        let value = self.host.store(candidate)?;
        if let Err(error) =
            self.host
                .kernel()
                .adopt_state(call, self.object, previous.revision, value)
        {
            self.host.drop_value(value);
            return Err(error);
        }
        let result = self.host.value(value);
        self.host.publish_state(self.object);
        self.host.flush();
        result
    }
}

/// The invocation of `context` that may change the state of `object`. Refuse a context of
/// another host or object, and one without an invocation, with `forbidden/state_owner`.
fn owner_call(host: &Host, object: core::Id, context: &Context) -> Result<core::Id> {
    context
        .call()
        .filter(|call| host.same(&context.host) && call.object == object)
        .map(|call| call.id)
        .ok_or_else(|| {
            Error::new(
                core::Code::Forbidden,
                core::Reason::StateOwner,
                "context does not own this state",
            )
        })
}

/// Refuse a candidate whose expected revision is not the current one.
fn revision_changed() -> Error {
    Error::new(
        core::Code::Conflict,
        core::Reason::StateRevision,
        "state revision changed",
    )
}

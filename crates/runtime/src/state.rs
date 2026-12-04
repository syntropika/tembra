use crate::{Context, Error, Host, Result, core};
use serde::Serialize;
use std::{marker::PhantomData, rc::Rc};

pub(crate) type StateEncoder<T> = Rc<dyn Fn(&T) -> Result<serde_json::Value>>;

type Validator<T> = Rc<dyn Fn(&T) -> Result<()>>;

/// Immutable snapshots stay in Rust. Validation runs before the kernel adopts their identity.
pub struct State<T> {
    host: Host,
    object: core::Id,
    validate: Validator<T>,
    encode: StateEncoder<T>,
    marker: PhantomData<T>,
}
impl<T> Clone for State<T> {
    /// Share the same state owner without copying its value.
    fn clone(&self) -> Self {
        Self {
            host: self.host.clone(),
            object: self.object,
            validate: self.validate.clone(),
            encode: self.encode.clone(),
            marker: PhantomData,
        }
    }
}
impl<T: Serialize + 'static> State<T> {
    /// Bind typed state access to one kernel object.
    pub(crate) fn new(
        host: Host,
        object: core::Id,
        initial: T,
        version: u32,
        validate: impl Fn(&T) -> Result<()> + 'static,
    ) -> Result<Self> {
        Self::new_encoded(
            host,
            object,
            initial,
            version,
            None,
            validate,
            Rc::new(|value| {
                serde_json::to_value(value)
                    .map_err(|error| Error::invalid(core::Reason::Serialization, error.to_string()))
            }),
        )
    }

    /// Bind an immutable schema and the codec used by portable observations.
    pub(crate) fn new_encoded(
        host: Host,
        object: core::Id,
        initial: T,
        version: u32,
        schema: Option<String>,
        validate: impl Fn(&T) -> Result<()> + 'static,
        encode: StateEncoder<T>,
    ) -> Result<Self> {
        validate(&initial)?;
        if let Ok(snapshot) = host.kernel().snapshot(object) {
            host.kernel()
                .check_state_schema(object, schema.as_deref())?;
            if snapshot.version != version {
                return Err(Error::invalid(
                    core::Reason::StateVersion,
                    "native state version changes require a migration adapter",
                ));
            }
            validate(host.value::<T>(snapshot.value)?.as_ref())?;
        } else {
            let value = host.store_encoded(initial, encode.clone())?;
            if let Err(error) = host
                .kernel()
                .initialize_state_with_schema(object, value, version, schema)
            {
                host.drop_value(value);
                return Err(error);
            }
        }
        Ok(Self {
            host,
            object,
            validate: Rc::new(validate),
            encode,
            marker: PhantomData,
        })
    }

    /// Read the typed value identified by the current snapshot.
    pub fn value(&self) -> Result<Rc<T>> {
        self.host
            .value(self.host.kernel().snapshot(self.object)?.value)
    }

    /// Read the immutable kernel revision and schema version without exposing a mutable value.
    pub fn snapshot(&self) -> Result<core::Snapshot> {
        self.host.kernel().snapshot(self.object)
    }

    /// Revalidate the current retained snapshot when the kernel prepares a replacement.
    pub(crate) fn validate_current(&self) -> Result<()> {
        (self.validate)(self.value()?.as_ref())
    }

    /// Failure leaves the snapshot unchanged. A candidate based on an obsolete revision is refused.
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

    fn update_checked(
        &self,
        context: &Context,
        expected_revision: Option<u64>,
        change: impl FnOnce(&T) -> Result<T>,
    ) -> Result<Rc<T>> {
        let call = context.invocation()?;
        if !self.host.same(&context.host) || call.object != self.object {
            return Err(Error::new(
                core::Code::Forbidden,
                "state_owner",
                "context does not own this state",
            ));
        }
        context.check()?;
        let previous = self.host.kernel().snapshot(self.object)?;
        if expected_revision.is_some_and(|expected| previous.revision != expected) {
            return Err(Error::new(
                core::Code::Conflict,
                core::Reason::StateRevision,
                "state revision changed",
            ));
        }
        let current = self.host.value::<T>(previous.value)?;
        let candidate = change(&current)?;
        (self.validate)(&candidate)?;
        context.check()?;
        let value = self.host.store_encoded(candidate, self.encode.clone())?;
        if let Err(error) =
            self.host
                .kernel()
                .adopt_state(call.id, self.object, previous.revision, value)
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

impl<T: 'static> State<T> {
    /// Read the kernel identity owning this state.
    pub fn owner(&self) -> core::Id {
        self.object
    }

    /// Read or observe immutable snapshots owned by this state object.
    pub fn readable(&self) -> crate::Readable<T> {
        crate::Readable::new(self.host.clone(), self.object, None)
    }
}

#[cfg(feature = "typed-state")]
impl State<serde_json::Value> {
    /// Apply a wire patch after admission and CAS checks, then validate the candidate once.
    pub fn apply_typed_patch_at(
        &self,
        context: &Context,
        expected_revision: u64,
        contract: &crate::TypedStateContract,
        patch: serde_json::Value,
    ) -> Result<Rc<serde_json::Value>> {
        self.update_at(context, expected_revision, |value| {
            self.host
                .kernel()
                .check_state_schema(self.object, Some(contract.schema()))?;
            if self.snapshot()?.version != contract.version() {
                return Err(Error::invalid(
                    core::Reason::StateVersion,
                    "typed patch uses a different state data version",
                ));
            }
            contract.patch_candidate(value, patch)
        })
    }
}

//! Native values cross a language only through the selected codec.

use super::*;
use crate::{StateContract, WitState, wit_state::WitCodec};

impl Host {
    /// Execute an admitted native call through its codec-compatible entrypoint.
    pub async fn invoke_portable(&self, call: core::Invocation, arguments: Value) -> Result<Value> {
        let (environment, handle) = {
            let objects = self.0.objects.borrow();
            let object = objects
                .get(&call.object)
                .and_then(|object| object.versions.get(&call.orb))
                .ok_or_else(|| Error::invalid(Reason::NativeObject, "object is not activated"))?;
            (
                object.environment.clone(),
                object
                    .implementation
                    .portable
                    .get(&call.method)
                    .cloned()
                    .ok_or_else(|| Error::invalid(Reason::NativeMethod, &call.method))?,
            )
        };
        let entered = self.context(call.root, Some(call))?;
        // JSON and RPC callers are data-only: a capability-bearing result, including a stream
        // end, is refused and closed. This boundary cannot hand out an early result, so it
        // returns, with a value or an error, only after the call's physical work has ended.
        let host = self.clone();
        self.spawn(async move {
            let (head, physical) = handle(
                environment,
                entered,
                crate::portable::Payload::data(arguments),
            )
            .await?
            .into_parts();
            let value = head.and_then(crate::portable::Payload::data_only);
            let settled = match physical {
                Some(physical) => physical.await,
                None => Ok(()),
            };
            match (value, settled) {
                (Ok(value), settled) => settled.map(|()| value),
                // The head's error is the one returned; a physical failure behind it would
                // otherwise be lost, so it is recorded like any other late physical failure.
                (Err(primary), Err(physical)) => {
                    host.0.errors.borrow_mut().push(physical);
                    Err(primary)
                }
                (Err(primary), Ok(())) => Err(primary),
            }
        })?
        .await
        .map_err(|_| Error::invalid(Reason::Executor, "native callback executor stopped"))?
    }

    /// Encode a WIT state value for another language: its canonical form, projected by its
    /// contract. Refuse other values with `invalid/local_value`.
    pub fn portable_value(&self, id: core::Id) -> Result<Value> {
        let (value, codec) = self.wit_record(id)?;
        codec.contract.portable(&(codec.encode)(value.as_ref())?)
    }

    /// Encode a WIT state value in its canonical form, for a reader of another Rust type.
    pub(crate) fn canonical_value(&self, id: core::Id) -> Result<Value> {
        let (value, codec) = self.wit_record(id)?;
        (codec.encode)(value.as_ref())
    }

    /// The retained WIT state value `id` and its codec, outside the table's borrow.
    fn wit_record(&self, id: core::Id) -> Result<(Data, WitCodec)> {
        self.0
            .values
            .borrow()
            .get(&id)
            .and_then(|record| Some((record.value.clone(), record.codec.clone()?)))
            .ok_or_else(|| Error::invalid(Reason::LocalValue, "this Rust value is not portable"))
    }

    /// Retain a value that only Rust code of its own type reads.
    pub(crate) fn store<T: 'static>(&self, value: T) -> Result<core::Id> {
        self.store_record(Rc::new(value), None)
    }

    /// Retain a WIT state value with the codec of its contract.
    pub(crate) fn store_wit<T: WitState>(
        &self,
        value: T,
        contract: &Rc<StateContract>,
    ) -> Result<core::Id> {
        self.store_record(Rc::new(value), Some(WitCodec::of::<T>(contract.clone())))
    }

    /// Allocate a value identity and retain the record under it.
    fn store_record(&self, value: Data, codec: Option<WitCodec>) -> Result<core::Id> {
        let id = self.kernel().allocate_handle()?;
        self.0
            .values
            .borrow_mut()
            .insert(id, ValueRecord { value, codec });
        Ok(id)
    }

    /// Resolve a retained native value with checked type conversion.
    pub(crate) fn value<T: 'static>(&self, id: core::Id) -> Result<Rc<T>> {
        self.0
            .values
            .borrow()
            .get(&id)
            .ok_or_else(type_error)?
            .value
            .clone()
            .downcast()
            .map_err(|_| type_error())
    }

    /// Resolve a retained WIT state value as `T`: the stored value when it has this type, or
    /// its canonical form decoded when another Rust type stored it.
    pub(crate) fn wit_value<T: WitState>(&self, id: core::Id) -> Result<Rc<T>> {
        match self.stored::<T>(id)? {
            Some(value) => Ok(value),
            None => Ok(Rc::new(T::decode(self.canonical_value(id)?)?)),
        }
    }

    /// The retained value `id` when it has type `T`.
    pub(crate) fn stored<T: 'static>(&self, id: core::Id) -> Result<Option<Rc<T>>> {
        Ok(self
            .0
            .values
            .borrow()
            .get(&id)
            .ok_or_else(type_error)?
            .value
            .clone()
            .downcast()
            .ok())
    }

    /// Release one native bridge value.
    pub fn drop_value(&self, id: core::Id) {
        self.0.values.borrow_mut().remove(&id);
    }
}

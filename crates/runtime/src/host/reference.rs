//! Native reference claims and typed calls.

use super::*;

use crate::portable::{FromPayload, IntoPayload, Issuer, Origin, Payload};

/// Encoding and decoding of one portable call. Arguments move by value so that capabilities
/// can travel; decoding receives the calling claim to anchor owned results.
type Boundary<A, R> = (
    Box<dyn FnOnce(A) -> Result<Payload>>,
    Box<dyn FnOnce(Payload, &Origin) -> Result<R>>,
);

/// A claim is released on drop. A running callback has its own physical kernel pin.
pub struct Reference {
    pub(super) host: Host,
    pub(super) id: core::Id,
    pub(super) object: core::Id,
    /// Keep a factory's result available even after its failed object is disposed.
    pub(super) native_ready: Option<Readiness>,
    pub(super) foreign_ready: Option<Shared<LocalBoxFuture<'static, Result<()>>>>,
    pub(super) released: Rc<crate::readable::ReadLifetime>,
}

pub(super) type Readiness = Shared<LocalBoxFuture<'static, Result<()>>>;

impl Reference {
    /// Encode the provider's current state through its portable boundary while this claim is live.
    pub fn state_snapshot(&self) -> Result<(core::Snapshot, Value)> {
        if self.status()? != core::Status::Live {
            return Err(Error::invalid(Reason::NotReady, "reference is not live"));
        }
        self.check_observable_state()?;
        let snapshot = self.host.kernel().snapshot(self.object)?;
        Ok((snapshot, self.host.portable_value(snapshot.value)?))
    }

    /// Read this reference's kernel identity.
    pub fn id(&self) -> core::Id {
        self.id
    }

    /// Read the object identity retained by this reference.
    pub fn object(&self) -> core::Id {
        self.object
    }

    /// Release this ownership claim once.
    pub fn release(&self) -> Result<()> {
        if !self.released.released.replace(true) {
            self.released.close();
            if self.foreign_ready.is_some() {
                self.host
                    .notify_foreign(super::signals::ForeignNotification::ReferenceReleased(
                        self.id,
                    ));
            }

            if !self.host.0.external_actions.get() {
                self.host.tick();
            }
            if self.host.kernel().status(self.id).is_err() {
                return Ok(());
            }
            self.host.kernel().release(self.id)?;
            self.host.kernel().forget_reference(self.id)?;
            self.host.flush();
        }
        Ok(())
    }

    /// Read this claim's lifecycle status, including deterministic release.
    pub fn status(&self) -> Result<core::Status> {
        if self.released.released.get() {
            Ok(core::Status::Released)
        } else {
            self.host.kernel().status(self.id)
        }
    }

    /// Waits for the kernel's activation program, including every resource opener.
    pub async fn ready(&self) -> Result<()> {
        self.ready_in(None).await
    }

    /// Wait for readiness under the caller's deadline and cancellation.
    /// Other references continue to share the same activation.
    pub async fn ready_with_context(&self, context: &Context) -> Result<()> {
        if !self.host.same(&context.host) {
            return Err(Error::invalid(Reason::Context, "foreign host context"));
        }
        if self.released.released.get() {
            return Err(Error::new(
                core::Code::Released,
                Reason::Reference,
                "the reference was released",
            ));
        }
        context.check()?;
        self.ready_in(Some(context)).await
    }

    /// Confirm the object is still live after activation.
    async fn ready_in(&self, context: Option<&Context>) -> Result<()> {
        self.activation(context).await?;
        match self.host.kernel().status(self.id)? {
            core::Status::Live => Ok(()),
            _ => Err(Error::invalid(Reason::NotReady, "object is not live")),
        }
    }

    /// Await the activation result retained by this claim.
    async fn activation(&self, context: Option<&Context>) -> Result<()> {
        let Some(ready) = self.native_ready.as_ref().or(self.foreign_ready.as_ref()) else {
            return Ok(());
        };
        if let Some(result) = ready.peek() {
            return result.clone();
        }
        if let Some(context) = context {
            self.host
                .kernel()
                .check_factory_reentry(context.root, context.frame(), self.object)?;
            return context.wait(ready.clone()).await;
        }
        ready.clone().await
    }

    /// Execute a typed local Rust call without requiring portable value traits.
    /// Arguments and results move as Rust values; nothing is serialized.
    pub async fn call<A: 'static, R: 'static>(
        &self,
        context: &Context,
        method: &str,
        arguments: A,
    ) -> Result<R> {
        self.invoke(context, method, arguments, None).await
    }

    /// Call the provider's portable entrypoint, whatever language or isolation it has.
    /// JavaScript arguments use tuples or vectors to represent the method's argument list.
    /// Results are decoded inside the managed call, so an owned capability that cannot be
    /// delivered is closed rather than leaked.
    pub async fn call_portable<A: IntoPayload + 'static, R: FromPayload + 'static>(
        &self,
        context: &Context,
        method: &str,
        arguments: A,
    ) -> Result<R> {
        let boundary: Boundary<A, R> = (Box::new(A::into_payload), Box::new(R::from_payload));
        self.invoke(context, method, arguments, Some(boundary))
            .await
    }

    /// Like [`Reference::call_portable`], but its caller keeps control of the admitted
    /// invocation: once admitted, it receives the [`IssuedCall`], which cancels exactly this call
    /// and waits for its physical end, and the call's result, which it may stop awaiting.
    pub async fn issue_portable<A: IntoPayload + 'static, R: FromPayload + 'static>(
        &self,
        context: &Context,
        method: &str,
        arguments: A,
    ) -> Result<(IssuedCall, LocalBoxFuture<'static, Result<R>>)> {
        let boundary: Boundary<A, R> = (Box::new(A::into_payload), Box::new(R::from_payload));
        self.issue(context, method, arguments, Some(boundary)).await
    }

    /// Only `Owned` can originate implicit self. Public payload arguments cannot forward a
    /// provider's retained receiver into another call.
    pub(crate) async fn call_borrowed<R: FromPayload + 'static>(
        &self,
        context: &Context,
        method: &str,
        arguments: Payload,
    ) -> Result<R> {
        let (_, result) = self.issue_borrowed(context, method, arguments).await?;
        result.await
    }

    /// [`Reference::call_borrowed`] with control of the admitted invocation.
    pub(crate) async fn issue_borrowed<R: FromPayload + 'static>(
        &self,
        context: &Context,
        method: &str,
        arguments: Payload,
    ) -> Result<(IssuedCall, LocalBoxFuture<'static, Result<R>>)> {
        let boundary: Boundary<Payload, R> = (Box::new(Ok), Box::new(R::from_payload));
        self.issue(context, method, arguments, Some(boundary)).await
    }

    async fn invoke<A: 'static, R: 'static>(
        &self,
        context: &Context,
        method: &str,
        arguments: A,
        boundary: Option<Boundary<A, R>>,
    ) -> Result<R> {
        let (_, result) = self.issue(context, method, arguments, boundary).await?;
        result.await
    }

    /// Admit one call issued from `context` and start it as managed work. The call's guard, not
    /// its caller, owns the invocation until it physically ends.
    async fn issue<A: 'static, R: 'static>(
        &self,
        context: &Context,
        method: &str,
        arguments: A,
        boundary: Option<Boundary<A, R>>,
    ) -> Result<(IssuedCall, LocalBoxFuture<'static, Result<R>>)> {
        if !self.host.same(&context.host) {
            return Err(Error::invalid(Reason::Context, "foreign host context"));
        }
        context.check()?;
        self.activation(Some(context)).await?;
        let call = self.host.kernel().begin_call_with_context(
            self.id,
            context.root,
            method,
            context.frame(),
            context.issuer(),
        )?;
        let issued = IssuedCall {
            host: self.host.clone(),
            call: call.id,
        };
        let route = self.route(&call, method, boundary.is_some());
        let foreign = matches!(route, Route::Foreign);
        let origin = Origin::new(
            self.host.clone(),
            self.id,
            self.object,
            foreign,
            call.orb,
            call.root,
        );
        let method_name = method.to_owned();
        let host = self.host.clone();
        let mut entered = host.context(call.root, Some(call.clone()))?;
        // Only the stream-opening root gives its own invocation an opening phase.
        if context.issuer().is_none() {
            entered.opening.clone_from(&context.opening);
        }
        let signal = entered.signal();
        let deadline = entered.deadline()?;
        #[cfg(feature = "rpc")]
        let rpc_request = context.rpc_request;
        #[cfg(not(feature = "rpc"))]
        let rpc_request = false;
        let receive = self.host.spawn_managed_settling(call.id, async move {
            if rpc_request && let Err(error) = signal.check_deadline(deadline) {
                return (Err(error), None);
            }
            let result = match (route, boundary) {
                (Route::Portable(environment, handle, issuer), Some((encode, decode))) => {
                    let (arguments, receiver) = match encode(arguments)
                        .and_then(|payload| payload.for_call(&issuer))
                    {
                        Ok(prepared) => prepared,
                        Err(error) => return (completion(&signal, deadline, Err(error)), None),
                    };
                    let (head, physical) = match handle(environment, entered, arguments).await {
                        Ok(outcome) => outcome.into_parts(),
                        Err(error) => return (completion(&signal, deadline, Err(error)), None),
                    };
                    // The values the head issued become the object version's here, before the
                    // head is bound and decoded, and published. A refused head is dropped,
                    // closing what it carries. Native decoding, or a refused attachment's
                    // close, may panic: only that step is caught, so the physical work and the
                    // receiver pin below are never lost with it.
                    let head = head.map(|payload| payload.issued_by(&issuer));
                    let head = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        completion(&signal, deadline, head).and_then(|payload| {
                            payload.bind_streams(&origin)?;
                            decode(payload, &origin)
                        })
                        .map(|value| Box::new(value) as Box<dyn std::any::Any>)
                    }))
                    .unwrap_or_else(|_| {
                        Err(Error::new(
                            core::Code::Unavailable,
                            "callback",
                            "native result decoding panicked",
                        ))
                    });
                    // Implicit self stays pinned until the call has physically ended; without
                    // remaining work the pin drops here, before the invocation finishes.
                    let physical = physical.map(|physical| {
                        async move {
                            let settled = physical.await;
                            drop(receiver);
                            settled
                        }
                        .boxed_local()
                    });
                    return (head, physical);
                }
                (Route::Local(environment, handle), None) => {
                    handle(environment, entered, Box::new(arguments)).await
                }
                (Route::Foreign, Some((encode, decode))) => {
                    async {
                        let value = encode(arguments)?.data_only()?;
                        let result = host
                            .foreign(serde_json::json!({
                                "kind": "invoke", "call": call.id, "frame": call.context, "input": value,
                            }))
                            .await?;
                        Ok(Box::new(decode(Payload::data(result), &origin)?) as Box<dyn std::any::Any>)
                    }
                    .await
                }
                (Route::Foreign, None) => Err(Error::invalid(
                    Reason::LocalValue,
                    "use call_portable for a foreign service",
                )),
                (Route::LocalOnly, _) => Err(Error::invalid(
                    Reason::LocalValue,
                    format!("{method_name} is a host-local method without a portable entrypoint"),
                )),
                _ => Err(Error::invalid(Reason::NativeMethod, method_name)),
            };
            (completion(&signal, deadline, result), None)
        })?;
        let result = async move {
            let result = receive.await.map_err(|_| {
                Error::invalid(Reason::Executor, "executor stopped before callback settled")
            })??;
            result
                .downcast::<R>()
                .map(|value| *value)
                .map_err(|_| type_error())
        }
        .boxed_local();
        Ok((issued, result))
    }

    /// Select the admitted call's entrypoint. Portable calls always use the provider's portable
    /// entrypoint, even for an in-process native provider; typed calls use its local one.
    fn route(&self, call: &core::Invocation, method: &str, portable: bool) -> Route {
        if !self.host.has_orb(call.orb) {
            return Route::Foreign;
        }
        let objects = self.host.0.objects.borrow();
        let Some(object) = objects
            .get(&call.object)
            .and_then(|object| object.versions.get(&call.orb))
        else {
            return Route::Missing;
        };
        let environment = object.environment.clone();
        let implementation = &object.implementation;
        if portable {
            match implementation.portable.get(method) {
                Some(handle) => Route::Portable(environment, handle.clone(), object.issuer.clone()),
                // A host-local method refuses every portable caller.
                None if implementation.local_only(method) => Route::LocalOnly,
                None => Route::Missing,
            }
        } else {
            implementation
                .local
                .get(method)
                .map_or(Route::Missing, |handle| {
                    Route::Local(environment, handle.clone())
                })
        }
    }
}

/// Preserve a confirmed value and classify an interrupted callback by its first cause.
fn completion<T>(
    signal: &Cancellation,
    deadline: Option<std::time::Instant>,
    result: Result<T>,
) -> Result<T> {
    result.map_err(|error| {
        // The executor owns its default deadline and already classified that expiry.
        if deadline.is_none() && error.code == core::Code::Expired {
            return error;
        }
        // Keep the callback's reason when it already reported the same interruption.
        if let Err(interruption) = signal.check_deadline(deadline)
            && interruption.code != error.code
        {
            return interruption;
        }
        error
    })
}

/// A dependency call as its caller issued it: the caller may cancel exactly this invocation,
/// and wait until it has physically ended.
///
/// Cancellation is logical. The call, and the calls it issued, observe it through their
/// context's signal, and admit no further work; their root, their caller and sibling calls are
/// unaffected. The call keeps running, counted by the kernel and owned by its managed task,
/// until it physically ends, however long a callee that ignores the signal takes.
#[derive(Clone)]
pub struct IssuedCall {
    host: Host,
    call: core::Id,
}

impl IssuedCall {
    /// The admitted invocation's kernel identity.
    pub fn id(&self) -> core::Id {
        self.call
    }

    /// Cancel this invocation and the calls it issued. Doing so again, or after the call
    /// ended, does nothing.
    pub fn cancel(&self) {
        let Ok(cancelled) = self.host.kernel().cancel_call(self.call) else {
            return;
        };
        for call in cancelled {
            self.host.cancel_call_signal(call);
        }
        self.host.flush();
    }

    /// Resolve once the invocation has physically ended: its managed task finished the call.
    pub async fn settled(&self) {
        while self.host.kernel().invocation(self.call).is_ok() {
            let (send, receive) = oneshot::channel();
            self.host.0.settled.borrow_mut().push(send);
            let _ = receive.await;
        }
    }
}

/// The entrypoint an admitted call dispatches to.
enum Route {
    Portable(crate::orb::Data, crate::orb::PortableMethod, Rc<Issuer>),
    Local(crate::orb::Data, crate::orb::LocalMethod),
    Foreign,
    LocalOnly,
    Missing,
}

impl Host {
    /// Share the object's pending readiness or its terminal activation result.
    pub(super) fn object_readiness(&self, object: core::Id) -> Option<Readiness> {
        self.0.objects.borrow().get(&object)?.activation.clone()
    }

    /// A second claim with exactly the same admission as `reference`, owned by the caller.
    pub(crate) fn duplicate_reference(
        &self,
        reference: core::Id,
        object: core::Id,
    ) -> Result<Reference> {
        let id = self.kernel().duplicate(reference)?;
        Ok(Reference {
            host: self.clone(),
            id,
            object,
            native_ready: self.object_readiness(object),
            foreign_ready: None,
            released: Rc::new(crate::readable::ReadLifetime::default()),
        })
    }
}

impl Drop for Reference {
    /// Release an unconsumed reference claim during destruction.
    fn drop(&mut self) {
        if let Err(error) = self.release() {
            self.host.0.errors.borrow_mut().push(error);
        }
    }
}

impl Reference {
    /// Require WIT state before creating an observer or encoding a reference snapshot.
    fn check_observable_state(&self) -> Result<()> {
        if self.host.kernel().state_is_typed(self.object)? {
            Ok(())
        } else {
            Err(Error::new(
                core::Code::Gone,
                Reason::State,
                "service has no WIT state",
            ))
        }
    }

    /// Read and observe the provider's WIT state as `T`, whether a native Orb or a component
    /// stores it. Bind all its observers to this claim's lifetime. Refuse a service without WIT
    /// state with `gone/state`.
    pub fn state<T: crate::WitState>(&self) -> Result<crate::Readable<T>> {
        if self.status()? != core::Status::Live {
            return Err(Error::invalid(Reason::NotReady, "reference is not live"));
        }
        self.check_observable_state()?;
        let view =
            crate::Readable::wit(self.host.clone(), self.object, Some(self.released.clone()));
        view.value()?;
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_native_callback_preserves_returned_values_and_orders_interruptions() {
        use crate::{Code, Service};
        use futures::channel::oneshot;
        use futures::executor::LocalPool;
        use std::{
            cell::Cell,
            time::{Duration, Instant},
        };

        struct ResetClock;
        impl Drop for ResetClock {
            fn drop(&mut self) {
                TEST_CLOCK.set(None);
            }
        }
        let _reset = ResetClock;
        let start = Instant::now();

        for (cancel_first, completed) in
            [(true, false), (false, false), (true, true), (false, true)]
        {
            TEST_CLOCK.set(Some(start));
            let (entered, started) = oneshot::channel();
            let (finish, settling) = oneshot::channel();
            let (entered, settling) = (Cell::new(Some(entered)), Cell::new(Some(settling)));
            let mut pool = LocalPool::new();
            let host = Host::new(pool.spawner());
            host.install(vec![Orb::new("late", 1).service(
                Service::new("late::test", |_| Ok(())).method("finish", move |_, _, (): ()| {
                    let settling = settling.take().unwrap();
                    entered.take().unwrap().send(()).unwrap();
                    async move {
                        settling.await.unwrap();
                        if completed {
                            Ok(42_u32)
                        } else {
                            Err(Error::invalid("callback", "callback stopped"))
                        }
                    }
                }),
            )])
            .unwrap();
            let reference = host
                .get("late::test", vec!["main".into()], "caller")
                .unwrap();
            pool.run_until(reference.ready()).unwrap();

            pool.run_until(host.root("caller", move |root| {
                async move {
                    let at = start + Duration::from_secs(1);
                    let context = root.with_deadline(at)?;
                    let settle = async {
                        started.await.unwrap();
                        if cancel_first {
                            root.cancel().unwrap();
                        }
                        TEST_CLOCK.set(Some(at + Duration::from_millis(1)));
                        if !cancel_first {
                            root.cancel().unwrap();
                        }
                        finish.send(()).unwrap();
                    };
                    let (result, ()) =
                        futures::join!(reference.call::<_, u32>(&context, "finish", ()), settle);
                    if completed {
                        assert_eq!(result?, 42);
                        return reference.release();
                    }
                    let error = result.unwrap_err();
                    let expected = if cancel_first {
                        (Code::Cancelled, "root")
                    } else {
                        (Code::Expired, "deadline")
                    };
                    assert_eq!((error.code, error.reason.as_str()), expected);
                    reference.release()
                }
                .boxed_local()
            }))
            .unwrap();
            pool.run_until(host.close()).unwrap();
        }
    }
}

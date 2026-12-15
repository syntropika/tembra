//! A logical root stays pinned until physical work settles.

use super::*;

impl Host {
    /// Issue a context for an active root and matching invocation.
    pub fn context(&self, root: core::Id, invocation: Option<core::Invocation>) -> Result<Context> {
        self.kernel().check_root(root)?;
        if invocation.as_ref().is_some_and(|call| call.root != root) {
            return Err(Error::invalid(
                Reason::Context,
                "invocation belongs to another root",
            ));
        }
        let frame = invocation.as_ref().map_or(0, |call| call.context);
        let deadline = if frame == 0 {
            None
        } else {
            self.kernel().context_deadline(root, frame)?
        };
        let root_signal = self.context_signal(root);
        let signal = invocation.as_ref().map_or_else(
            || root_signal.clone(),
            |call| self.call_signal(root, &root_signal, call.id),
        );
        Ok(Context {
            host: self.clone(),
            root,
            frame,
            deadline,
            opening: None,
            call: invocation,
            #[cfg(feature = "rpc")]
            rpc_request: false,
            signal,
            _root_signal: root_signal,
            owner: None,
        })
    }

    /// Run an operation while a guard retains its root lifetime.
    pub async fn root<T>(
        &self,
        principal: &str,
        operation: impl FnOnce(Context) -> LocalBoxFuture<'static, Result<T>>,
    ) -> Result<T> {
        let root = self.kernel().begin_root(principal)?;
        let context = self.context(root, None)?;
        let _guard = RootGuard {
            host: self.clone(),
            root,
        };
        operation(context).await
    }
}

impl Host {
    /// Run a root operation as a task of this host instead of the caller's future.
    ///
    /// The root lives until the operation itself completes, whoever (if anyone) awaits the
    /// returned receiver: dropping it neither ends the root nor stops the operation. The task is
    /// tracked like every callback, so [`Host::close`] waits for it. Use it when work admitted
    /// under the root must outlive the caller's own wait, for example a response that keeps
    /// streaming after its headers were handed to the application.
    pub fn spawn_root<T: 'static>(
        &self,
        principal: &str,
        operation: impl FnOnce(Context) -> LocalBoxFuture<'static, Result<T>> + 'static,
    ) -> Result<futures::channel::oneshot::Receiver<Result<T>>> {
        let host = self.clone();
        let principal = principal.to_owned();
        self.spawn(async move { host.root(&principal, operation).await })
    }
}

pub(super) struct RootGuard {
    pub(super) host: Host,
    pub(super) root: core::Id,
}

impl Drop for RootGuard {
    /// End the root's logical lifetime and dispatch pending cleanup.
    fn drop(&mut self) {
        if let Err(error) = self.host.kernel().end_root(self.root) {
            self.host.0.errors.borrow_mut().push(error);
        }
        self.host.end_context(self.root);
        self.host
            .notify_foreign(super::signals::ForeignNotification::RootEnded(self.root));
        self.host.flush();
    }
}

/// Contexts are issued by a host, and become unusable when their root or invocation ends.
#[derive(Clone)]
pub struct Context {
    frame: core::Id,
    deadline: Option<core::ContextDeadline>,
    pub(crate) opening: Option<Rc<StreamOpening>>,
    pub(crate) host: Host,
    pub root: core::Id,
    call: Option<core::Invocation>,
    /// Remote results preserve interruption at method entry and settlement.
    #[cfg(feature = "rpc")]
    pub(crate) rpc_request: bool,
    /// Keep the invocation or root cancellation and its first cause alive.
    signal: Cancellation,
    /// Retain the root mirror while an entered call can outlive its caller.
    _root_signal: Cancellation,
    /// The owner of the resource whose opener or closer runs with this context, which has no
    /// invocation: the Orb the record of a `log` is attributed to, and the object whose address
    /// `address` answers, for a resource of an object.
    owner: Option<Owner>,
}

/// Share the producer's effective opening deadline with the RPC publisher.
pub(crate) struct StreamOpening {
    active: Rc<Cell<bool>>,
    deadline: Cell<Option<std::time::Instant>>,
}

impl StreamOpening {
    /// Begin opening before the producer has been admitted.
    #[cfg(feature = "rpc")]
    pub(crate) fn new() -> Self {
        Self {
            active: Rc::new(Cell::new(true)),
            deadline: Cell::new(None),
        }
    }

    /// End opening before the header reaches the peer.
    #[cfg(feature = "rpc")]
    pub(crate) fn publish(&self) {
        self.active.set(false);
    }
}

/// The owner of a resource, as the context of its opener or closer knows it: the name of the Orb,
/// read when the resource is declared, since the opener of a resource a reload adds runs before
/// the kernel commits the new revision, and the closer of one a reload keeps runs after it has
/// forgotten the revision that declared it; none for a resource of the host, which no Orb owns.
#[derive(Clone)]
pub(super) struct Owner {
    pub(super) orb: Option<String>,
    pub(super) object: Option<core::Id>,
}

impl Context {
    /// Set an absolute monotonic deadline for this context and its descendant calls.
    /// An inherited earlier deadline still applies.
    pub fn with_deadline(&self, deadline: std::time::Instant) -> Result<Self> {
        self.derive_deadline(deadline, None)
    }

    /// Keep a producer's executor deadline scoped to opening, even without a wire timeout.
    #[doc(hidden)]
    pub fn with_callback_deadline(&self, deadline: std::time::Instant) -> Result<Self> {
        let context = self.derive_deadline(
            deadline,
            self.opening.as_ref().map(|opening| opening.active.clone()),
        )?;
        if let Some(opening) = &self.opening {
            opening.deadline.set(context.active_deadline());
        }
        Ok(context)
    }

    /// Retain the effective deadline without changing the context's authority.
    fn derive_deadline(
        &self,
        deadline: std::time::Instant,
        opening: Option<Rc<Cell<bool>>>,
    ) -> Result<Self> {
        self.check()?;
        let (frame, deadline) = self.host.kernel().derive_deadline(
            self.root,
            self.frame,
            self.issuer(),
            deadline,
            opening,
        )?;
        Ok(Self {
            frame,
            deadline: Some(deadline),
            ..self.clone()
        })
    }

    /// Read the deadline propagated by the caller, if one was set and still applies.
    pub fn deadline(&self) -> Result<Option<std::time::Instant>> {
        self.check_lifetime()?;
        Ok(self.active_deadline())
    }

    /// Read the deadline independently of cancellation so the first cause can be resolved.
    fn active_deadline(&self) -> Option<std::time::Instant> {
        let inherited = self
            .deadline
            .as_ref()
            .and_then(core::ContextDeadline::active);
        let opening = self.opening.as_ref().and_then(|opening| {
            opening
                .active
                .get()
                .then(|| opening.deadline.get())
                .flatten()
        });
        inherited.into_iter().chain(opening).min()
    }

    /// This context as a resource's opener or closer gets it: attributed to the resource's owner,
    /// and, for an opener, cancelled with the resource's own signal.
    pub(super) fn owned(mut self, owner: Owner, signal: Option<Cancellation>) -> Self {
        self.owner = Some(owner);
        if let Some(signal) = signal {
            self.signal = signal;
        }
        self
    }
}

impl Context {
    /// Read the frame identity for local adapter calls.
    pub fn frame(&self) -> core::Id {
        self.frame
    }

    /// Derive values without extending identity or invocation lifetime.
    pub fn with<T: core::ContextDatum>(&self, key: &core::ContextKey<T>, value: T) -> Result<Self> {
        self.check()?;
        let frame = self.host.kernel().derive_context(
            self.root,
            self.frame,
            self.call.as_ref().map(|call| call.id),
            key.contract(),
            value.into_value(),
        )?;
        Ok(Self {
            frame,
            ..self.clone()
        })
    }

    /// Retain the admitted isolated revision in this invocation's private execution ancestry.
    pub fn enter_execution(&self) -> Result<Self> {
        self.check()?;
        let call = self.invocation()?;
        let frame = self.host.kernel().enter_execution(call.id, self.frame)?;
        Ok(Self {
            frame,
            ..self.clone()
        })
    }

    /// Read typed metadata while this invocation remains valid.
    pub fn value<T: core::ContextDatum>(&self, key: &core::ContextKey<T>) -> Result<Option<T>> {
        self.check()?;
        if self.frame == 0 {
            return Ok(None);
        }
        self.host
            .kernel()
            .context_value(self.root, self.frame, &key.contract())?
            .map(T::from_value)
            .transpose()
    }

    /// Reject an expired root, or a completed invocation or one its caller cancelled.
    pub fn check(&self) -> Result<()> {
        let lifetime = self.check_lifetime();
        let deadline = self.active_deadline();
        if deadline.is_some()
            && !lifetime
                .as_ref()
                .is_err_and(|error| error.code != core::Code::Cancelled)
        {
            self.signal.check_deadline(deadline)?;
        }
        lifetime
    }

    /// Check that the kernel still recognizes this context.
    fn check_lifetime(&self) -> Result<()> {
        self.host.kernel().check_root(self.root)?;
        if let Some(call) = &self.call {
            self.host.kernel().check_call(call.id)?;
        }
        Ok(())
    }

    /// End a logical wait when this context expires or is cancelled.
    pub(crate) async fn wait<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        self.check()?;
        let expired = async {
            match self.active_deadline() {
                Some(at) => {
                    futures_timer::Delay::new(at.saturating_duration_since(monotonic_now())).await
                }
                None => std::future::pending().await,
            }
        };
        let result = futures::select_biased! {
            () = self.signal.cancelled().fuse() => None,
            () = expired.fuse() => None,
            result = std::pin::pin!(work.fuse()) => Some(result),
        };
        self.check()?;
        self.signal.check_deadline(self.active_deadline())?;
        result.unwrap_or_else(|| {
            Err(Error::new(
                core::Code::Expired,
                Reason::Deadline,
                "the call deadline elapsed",
            ))
        })
    }

    /// Signal root cancellation without releasing physical ownership.
    pub fn cancel(&self) -> Result<()> {
        self.host.kernel().cancel_root(self.root)?;
        self.host.cancel_context(self.root);
        self.host.flush();
        Ok(())
    }

    /// Read the identity retained by this root.
    pub fn principal(&self) -> Result<String> {
        self.host.kernel().root_principal(self.root)
    }

    /// Read the canonical address of the object running this invocation, as
    /// [`Declaration::address`] reads it while the object declares; in the opener or closer of an
    /// object's resource, the address of that object.
    pub fn address(&self) -> Result<core::Address> {
        let object = match (&self.call, &self.owner) {
            (Some(call), _) => call.object,
            (
                None,
                Some(Owner {
                    object: Some(object),
                    ..
                }),
            ) => *object,
            (None, _) => self.invocation()?.object,
        };
        self.host.kernel().object_address(object)
    }

    /// The name of the Orb a record of this context is attributed to: the one running the
    /// invocation, or the one owning the resource whose opener or closer runs, as it was named
    /// when the resource was declared.
    pub(super) fn attributed(&self) -> Result<String> {
        match (&self.call, &self.owner) {
            (Some(call), _) => Ok(self.host.kernel().orb(call.orb)?.declaration.name),
            (None, Some(Owner { orb: Some(orb), .. })) => Ok(orb.clone()),
            (None, _) => {
                let call = self.invocation()?;
                Ok(self.host.kernel().orb(call.orb)?.declaration.name)
            }
        }
    }

    /// The entered invocation that issues calls made from this context, if any.
    pub(crate) fn issuer(&self) -> Option<core::Id> {
        self.call.as_ref().map(|call| call.id)
    }

    /// Require an admitted call context for owner operations.
    pub fn invocation(&self) -> Result<core::Invocation> {
        self.call
            .clone()
            .ok_or_else(|| Error::invalid(Reason::Context, "an entered invocation is required"))
    }

    /// The entered invocation, without a copy.
    pub(crate) fn call(&self) -> Option<&core::Invocation> {
        self.call.as_ref()
    }

    /// The WIT state handle of the object that runs this context's invocation.
    ///
    /// Refuse a context without an object's invocation with `forbidden/state_owner`, an object
    /// whose service declares no WIT state with `invalid/state`, and another type than the
    /// service's with `invalid/state_type`.
    pub fn state<T: crate::WitState>(&self) -> Result<crate::State<T>> {
        let call = self
            .call
            .as_ref()
            .filter(|call| call.object != 0)
            .ok_or_else(|| {
                Error::new(
                    core::Code::Forbidden,
                    Reason::StateOwner,
                    "no object's invocation runs this context",
                )
            })?;
        let contract = self
            .host
            .0
            .objects
            .borrow()
            .get(&call.object)
            .and_then(|object| object.versions.get(&call.orb))
            .and_then(|environment| environment.implementation.state.as_ref())
            .ok_or_else(|| Error::invalid(Reason::State, "the service declares no WIT state"))?
            .contract::<T>()?
            .clone();
        Ok(crate::State::bound(
            self.host.clone(),
            call.object,
            contract,
        ))
    }
}

impl Context {
    /// Observe cancellation of this operation's root, including host shutdown. An entered
    /// invocation's signal also fires when its caller cancels that invocation (or one it
    /// descends from); that never cancels the root or sibling calls.
    pub fn signal(&self) -> Cancellation {
        self.signal.clone()
    }
}

impl Host {
    /// One shared signal per entered invocation, created when first observed: cancelled at once
    /// if its root or the invocation itself already was. The root's signal answers for the root,
    /// as a signal read earlier would: its normal end cancels nothing of the call.
    fn call_signal(
        &self,
        root: core::Id,
        root_signal: &Cancellation,
        call: core::Id,
    ) -> Cancellation {
        let mut signals = self.0.call_signals.borrow_mut();
        if let Some(signal) = signals.get(&call).and_then(|(_, signal)| signal.upgrade()) {
            return Cancellation(signal);
        }
        let signal = Cancellation::for_call(self, call);
        if root_signal.is_cancelled() {
            signal.cancel();
        } else if self.kernel().call_cancelled(call) {
            signal.cancel_because("call");
        }
        signals.insert(call, (root, Rc::downgrade(&signal.0)));
        signal
    }

    /// Mirror a kernel call cancellation into that invocation's signal, if it is observed.
    pub fn cancel_call_signal(&self, call: core::Id) {
        let signal = self
            .0
            .call_signals
            .borrow()
            .get(&call)
            .and_then(|(_, signal)| signal.upgrade());
        if let Some(signal) = signal {
            Cancellation(signal).cancel_because("call");
        }
    }

    /// The signal of a root, for a context of it: the one its other contexts hold, or a new one.
    /// A context is issued only for a root neither ended nor cancelled, so a new signal starts
    /// uncancelled, and the root's cancellation reaches it while a context holds it.
    fn context_signal(&self, root: core::Id) -> Cancellation {
        let mut signals = self.0.context_signals.borrow_mut();
        // Each context of a root asks for its signal: only a new one sweeps the released ones.
        if let Some(signal) = signals.get(&root).and_then(std::rc::Weak::upgrade) {
            return Cancellation(signal);
        }
        signals.retain(|_, signal| signal.strong_count() != 0);
        let signal = Cancellation::new("root");
        signals.insert(root, Rc::downgrade(&signal.0));
        signal
    }

    /// Private lifecycle notification for waiting acquisition, never exposed as Context::signal.
    /// Normal root completion must not cancel admitted or streaming physical work.
    fn root_end_signal(&self, root: core::Id) -> Cancellation {
        let mut signals = self.0.root_end_signals.borrow_mut();
        signals.retain(|_, signal| signal.strong_count() != 0);
        if let Some(signal) = signals.get(&root).and_then(std::rc::Weak::upgrade) {
            return Cancellation(signal);
        }
        let signal = Cancellation::new("root_end");
        if self.kernel().check_root(root).is_err() {
            signal.cancel();
        }
        signals.insert(root, Rc::downgrade(&signal.0));
        signal
    }

    /// Mirror a shared kernel cancellation action into native context signals, and cancel the
    /// stream ends delivered to this root at once.
    pub fn cancel_context(&self, root: core::Id) {
        if let Some(signal) = self
            .0
            .context_signals
            .borrow()
            .get(&root)
            .and_then(std::rc::Weak::upgrade)
        {
            Cancellation(signal).cancel();
        }
        // Signals of the root's entered invocations observe the root too.
        let calls: Vec<_> = self
            .0
            .call_signals
            .borrow()
            .values()
            .filter(|(owner, _)| *owner == root)
            .filter_map(|(_, signal)| signal.upgrade())
            .collect();
        for signal in calls {
            Cancellation(signal).cancel_because("root");
        }
        for stream in self.root_streams(root, false) {
            stream.cancel_root();
        }
    }

    /// Bind a delivered stream end to the root that received it.
    pub(crate) fn bind_root_stream(
        &self,
        root: core::Id,
        stream: std::rc::Weak<dyn crate::portable::RootStream>,
    ) -> Result<()> {
        self.kernel().check_root(root)?;
        let mut claims = self.0.root_references.borrow_mut();
        let streams = &mut claims.entry(root).or_default().streams;
        streams.retain(|stream| stream.strong_count() != 0);
        streams.push(stream);
        Ok(())
    }

    /// The live stream ends of a root, taken out of the registry when the root ends. Collected
    /// first, so a stream's close never runs while the registry is borrowed.
    fn root_streams(&self, root: core::Id, take: bool) -> Vec<Rc<dyn crate::portable::RootStream>> {
        let mut claims = self.0.root_references.borrow_mut();
        let Some(claims) = claims.get_mut(&root) else {
            return Vec::new();
        };
        let streams = if take {
            std::mem::take(&mut claims.streams)
        } else {
            claims.streams.clone()
        };
        streams.iter().filter_map(std::rc::Weak::upgrade).collect()
    }
}

impl Context {
    /// Acquire a reference whose claim is revoked when this operation's root ends.
    pub fn get(
        &self,
        service: &str,
        key: Vec<String>,
        options: crate::AcquisitionOptions,
    ) -> Result<Rc<Reference>> {
        self.check()?;
        let reference =
            Rc::new(
                self.host
                    .get_with_options(service, key, &self.principal()?, options)?,
            );
        self.host
            .0
            .root_references
            .borrow_mut()
            .entry(self.root)
            .or_default()
            .references
            .push(reference.clone());
        Ok(reference)
    }
}

impl Context {
    /// Acquire under this root after the exact previous instance physically closes.
    /// Cancellation or root expiry ends only this wait; it never interrupts the old cleanup.
    /// The principal, context and admission requirements are checked again on every attempt.
    /// Use [`Reference::ready`] separately to await the new instance's activation.
    pub async fn get_wait(
        &self,
        service: &str,
        key: Vec<String>,
        options: crate::AcquisitionOptions,
    ) -> Result<Rc<Reference>> {
        loop {
            match self.get(service, key.clone(), options.clone()) {
                Ok(reference) => return Ok(reference),
                Err(error) => {
                    let wait = self
                        .host
                        .closing(service, &key, &self.principal()?, error)?;
                    let root_signal = self.host.root_end_signal(self.root);
                    self.wait(async {
                        match futures::future::select(
                            std::pin::pin!(root_signal.cancelled()),
                            std::pin::pin!(wait),
                        )
                        .await
                        {
                            futures::future::Either::Left(_) => root_signal.check(),
                            futures::future::Either::Right(_) => Ok(()),
                        }
                    })
                    .await?;
                }
            }
        }
    }

    /// Access the native environment shared by the currently entered orb.
    pub fn orb<T: 'static>(&self) -> Result<Rc<T>> {
        self.check()?;
        let call = self.invocation()?;
        self.host
            .0
            .orb_values
            .borrow()
            .get(&call.orb)
            .cloned()
            .ok_or_else(|| Error::invalid(Reason::Orb, "orb environment unavailable"))?
            .downcast::<T>()
            .map_err(|_| type_error())
    }

    /// Access a host-owned resource during an active operation.
    pub fn resource<T: 'static>(&self, name: &str) -> Result<Resource<T>> {
        self.check()?;
        self.host.resource(name)
    }
}

impl Host {
    /// Revoke native claims acquired inside a root whose logical wait has ended.
    /// Shared drivers call this for roots they issue themselves.
    /// Stream ends delivered to the root are closed first, so their producers stop before the
    /// root's claims are revoked; a retained end then refuses every read.
    pub fn end_context(&self, root: core::Id) {
        let ended = self
            .0
            .root_end_signals
            .borrow_mut()
            .remove(&root)
            .and_then(|signal| signal.upgrade());
        if let Some(ended) = ended {
            Cancellation(ended).cancel();
        }
        for stream in self.root_streams(root, true) {
            stream.end_root();
        }
        let references = self
            .0
            .root_references
            .borrow_mut()
            .remove(&root)
            .unwrap_or_default()
            .references;
        for reference in references {
            if let Err(error) = reference.release() {
                self.0.errors.borrow_mut().push(error);
            }
        }
    }
}

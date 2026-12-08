//! Build native state and resources during synchronous declaration.

use super::*;

#[derive(Clone)]
pub struct Declaration {
    pub(super) host: Host,
    pub(super) object: core::Id,
    pub(super) owner: core::Owner,
    pub(super) orb: core::Id,
    pub(super) draft: Rc<super::scopes::Draft>,
}

impl Declaration {
    /// Reject declaration calls after the factory has returned.
    pub(super) fn check_declaration(&self) -> Result<()> {
        if self.draft.sealed.get() {
            Err(Error::invalid(Reason::ScopeClosed, "declaration has ended"))
        } else {
            Ok(())
        }
    }

    /// Read the native object's canonical service address.
    pub fn address(&self) -> Result<core::Address> {
        self.host.kernel().object_address(self.object)
    }

    /// Declare object state readable only through the owner's returned handle.
    pub fn internal_state<T: 'static>(
        &self,
        initial: T,
        version: u32,
        validate: impl Fn(&T) -> Result<()> + 'static,
    ) -> Result<State<T>> {
        self.check_state_declaration()?;
        let state = State::new(self.host.clone(), self.object, initial, version, validate)?;
        self.draft.state_version.set(Some(version));
        let check = state.clone();
        self.draft
            .state_checks
            .borrow_mut()
            .push(Rc::new(move || check.validate_current()));
        Ok(state)
    }

    /// Declare state whose values and portable observations share one checked WIT schema.
    #[cfg(feature = "typed-state")]
    pub fn typed_state(
        &self,
        initial: Value,
        contract: crate::TypedStateContract,
        validate: impl Fn(&Value) -> Result<()> + 'static,
    ) -> Result<State<Value>> {
        self.check_state_declaration()?;
        let version = contract.version();
        let schema = contract.schema().to_owned();
        let encoder = contract.clone();
        let state = State::new_encoded(
            self.host.clone(),
            self.object,
            initial,
            version,
            Some(schema),
            move |value| {
                contract.validate(value)?;
                validate(value)
            },
            Some(Rc::new(move |value| encoder.portable(value))),
        )?;
        self.draft.state_version.set(Some(version));
        let check = state.clone();
        self.draft
            .state_checks
            .borrow_mut()
            .push(Rc::new(move || check.validate_current()));
        Ok(state)
    }

    fn check_state_declaration(&self) -> Result<()> {
        self.check_declaration()?;
        if self.draft.state_version.get().is_some() {
            return Err(Error::invalid(
                Reason::State,
                "an object declares exactly one state",
            ));
        }
        if self.host.0.pending_orbs.borrow().contains_key(&self.orb)
            && self.host.kernel().snapshot(self.object).is_err()
        {
            return Err(Error::new(
                core::Code::Unsupported,
                "state_migration",
                "adding state during replacement requires a transactional migration adapter",
            ));
        }
        Ok(())
    }

    /// Add an adapter-owned check of retained state during the kernel's replacement program.
    pub fn validate_on_reload(&self, check: impl Fn() -> Result<()> + 'static) -> Result<()> {
        self.check_declaration()?;
        if self.draft.state_version.get().is_none() {
            return Err(Error::invalid(
                Reason::State,
                "declare state before adding its reload validator",
            ));
        }
        self.draft.state_checks.borrow_mut().push(Rc::new(check));
        Ok(())
    }

    /// Declares a synchronous opener. The kernel runs it after the factory returns.
    pub fn resource<T: 'static>(
        &self,
        name: &str,
        version: u32,
        open: impl FnOnce() -> Result<T> + 'static,
        close: impl FnOnce(Rc<T>, Context) -> LocalBoxFuture<'static, Result<()>> + 'static,
    ) -> Result<Resource<T>> {
        self.resource_async(
            name,
            version,
            &[],
            move |_| async move { open() }.boxed_local(),
            close,
        )
    }

    /// Declares an asynchronous resource whose dependencies must physically open first. The
    /// opener and the closer each get a context of the resource's owner, outside any call: its
    /// `log` is attributed to the owning Orb, its `address` is the owning object's, for a resource
    /// of an object, and the opener's `signal` is the resource's own, which a cancelled opening
    /// fires; its `principal` is `host`, as a cleanup's.
    pub fn resource_async<T: 'static>(
        &self,
        name: &str,
        version: u32,
        dependencies: &[ResourceKey],
        open: impl FnOnce(Context) -> LocalBoxFuture<'static, Result<T>> + 'static,
        close: impl FnOnce(Rc<T>, Context) -> LocalBoxFuture<'static, Result<()>> + 'static,
    ) -> Result<Resource<T>> {
        self.check_declaration()?;
        if self.draft.resource_names.borrow().contains(name) {
            return Err(Error::invalid(
                Reason::Resource,
                "resource names must be unique in a declaration",
            ));
        }
        if self.owner == core::Owner::Host && self.host.0.host_resources.borrow().contains_key(name)
        {
            return Err(Error::invalid(
                Reason::Resource,
                "host resource names must be unique",
            ));
        }
        if dependencies
            .iter()
            .any(|dependency| !self.host.same(&dependency.host))
        {
            return Err(Error::invalid(
                Reason::ResourceHost,
                "resource dependencies belong to another host",
            ));
        }
        let record = self.host.kernel().resource(
            self.owner,
            name.into(),
            version,
            false,
            dependencies
                .iter()
                .map(|dependency| dependency.id)
                .collect(),
        )?;
        self.draft.resource_names.borrow_mut().insert(name.into());
        self.draft.resources.borrow_mut().push(record.id);
        if record.value.is_some() || self.host.0.openers.borrow().contains_key(&record.id) {
            return Ok(Resource {
                key: ResourceKey {
                    host: self.host.clone(),
                    id: record.id,
                    name: name.into(),
                    version,
                },
                marker: std::marker::PhantomData,
            });
        }
        if self.owner == core::Owner::Host {
            self.host.0.host_resources.borrow_mut().insert(
                name.into(),
                ResourceKey {
                    host: self.host.clone(),
                    id: record.id,
                    name: name.into(),
                    version,
                },
            );
        }
        let host = self.host.clone();
        let resource = record.id;
        let signal = ResourceSignal::new("resource");
        self.host
            .0
            .cancellations
            .borrow_mut()
            .insert(resource, signal.clone());
        // The Orb's name now: a reload opens a new revision's resources before the kernel commits
        // the revision, and closes a kept resource through the closer of the revision that declared
        // it, once the kernel has forgotten that revision.
        let owner = super::context::Owner {
            orb: match self.owner {
                core::Owner::Host => None,
                core::Owner::Orb(_) | core::Owner::Object(_) => {
                    Some(self.host.orb_info(self.orb)?.declaration.name)
                }
            },
            object: match self.owner {
                core::Owner::Object(object) => Some(object),
                core::Owner::Host | core::Owner::Orb(_) => None,
            },
        };
        self.host.0.openers.borrow_mut().insert(
            resource,
            Box::new(move |context| {
                async move {
                    signal.check()?;
                    let context = context.owned(owner.clone(), Some(signal.clone()));
                    let value = Rc::new(open(context).await?);
                    let id = host.kernel().allocate_handle()?;
                    host.0.values.borrow_mut().insert(
                        id,
                        ValueRecord {
                            value: value.clone(),
                            portable: None,
                        },
                    );
                    host.0.closers.borrow_mut().insert(
                        resource,
                        Box::new(move |context| close(value, context.owned(owner, None))),
                    );
                    if let Err(error) = host.kernel().resource_opened(resource, id) {
                        host.drop_value(id);
                        return Err(error);
                    }
                    signal.check()
                }
                .boxed_local()
            }),
        );
        Ok(Resource {
            key: ResourceKey {
                host: self.host.clone(),
                id: resource,
                name: name.into(),
                version,
            },
            marker: std::marker::PhantomData,
        })
    }
}

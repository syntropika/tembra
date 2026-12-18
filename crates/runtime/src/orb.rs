use crate::core::Reason;
use crate::{
    Context, Declaration, Error, Result, core,
    portable::{Outcome, Payload},
};
use futures::{FutureExt, future::LocalBoxFuture};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::BTreeSet;
use std::{any::Any, collections::BTreeMap, future::Future, rc::Rc};

pub(crate) type Data = Rc<dyn Any>;
pub(crate) type Factory = Rc<dyn Fn(Declaration) -> Result<Data>>;
#[derive(Clone)]
pub(crate) enum ServiceFactory {
    Sync(Factory),
    Async(Rc<dyn Fn(Declaration) -> LocalBoxFuture<'static, Result<Data>>>),
}

pub(crate) type LocalMethod =
    Rc<dyn Fn(Data, Context, Box<dyn Any>) -> LocalBoxFuture<'static, Result<Box<dyn Any>>>>;
pub(crate) type PortableMethod =
    Rc<dyn Fn(Data, Context, Payload) -> LocalBoxFuture<'static, Result<Outcome>>>;
pub(crate) type BeforeCreate = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Data>>>;
type Access = Rc<dyn Fn(&str) -> BTreeSet<String>>;

#[derive(Clone)]
pub(crate) struct Implementation {
    pub factory: ServiceFactory,
    pub local: BTreeMap<String, LocalMethod>,
    pub portable: BTreeMap<String, PortableMethod>,
    pub before_create: Option<BeforeCreate>,
    #[cfg(feature = "rpc")]
    pub contract: Option<Result<(String, tembra_contracts::PreparedContract, String)>>,
    pub access: Option<Access>,
    /// The WIT state that each object of the service declares.
    pub state: Option<crate::wit_state::ServiceState>,
}

/// A typed service. Methods execute once; only the portable entrypoint invokes serde.
pub struct Service<E> {
    pub(crate) metadata: core::Service,
    pub(crate) implementation: Implementation,
    marker: std::marker::PhantomData<E>,
}

/// How a method bound with [`Service::method_with`] reads its portable arguments and writes its
/// result, in place of serde, so its Rust types need no serde implementation.
pub struct Codec<A, R> {
    /// Read the arguments' JSON, or refuse it with a message: the call then fails with
    /// [`Reason::Arguments`] before its callback runs.
    pub decode: fn(Value) -> std::result::Result<A, String>,
    /// Write the result as JSON, or refuse it with a message: the call then fails with
    /// [`Reason::Result`].
    pub encode: fn(R) -> std::result::Result<Value, String>,
}

impl<E: 'static> Service<E> {
    /// Create a native declaration with explicit identity and default options.
    pub fn new(
        name: impl Into<String>,
        create: impl Fn(Declaration) -> Result<E> + 'static,
    ) -> Self {
        let factory = Rc::new(move |declaration| Ok(Rc::new(create(declaration)?) as Data));
        Self::with_factory(name, ServiceFactory::Sync(factory))
    }

    /// Create a service whose object factory can await prerequisite calls before activation.
    pub fn new_async<Fut>(
        name: impl Into<String>,
        create: impl Fn(Declaration) -> Fut + 'static,
    ) -> Self
    where
        Fut: Future<Output = Result<E>> + 'static,
    {
        let factory = Rc::new(move |declaration| {
            let creating = create(declaration);
            async move { Ok(Rc::new(creating.await?) as Data) }.boxed_local()
        });
        Self::with_factory(name, ServiceFactory::Async(factory))
    }

    /// Keep native activation and method registration independent of factory timing.
    fn with_factory(name: impl Into<String>, factory: ServiceFactory) -> Self {
        Self {
            metadata: core::Service::new(name, std::iter::empty::<String>()),
            implementation: Implementation {
                factory,
                local: BTreeMap::new(),
                portable: BTreeMap::new(),
                before_create: None,
                #[cfg(feature = "rpc")]
                contract: None,
                access: None,
                state: None,
            },
            marker: std::marker::PhantomData,
        }
    }

    /// Wait for an adapter's executor before running the synchronous declaration factory.
    pub fn before_create<P, F, Fut>(mut self, prepare: F) -> Self
    where
        P: 'static,
        F: Fn() -> Fut + 'static,
        Fut: Future<Output = Result<P>> + 'static,
    {
        self.implementation.before_create = Some(Rc::new(move || {
            let ready = prepare();
            async move { Ok(Rc::new(ready.await?) as Data) }.boxed_local()
        }));
        self
    }

    /// Declare the canonical ABI signature used by typed dependency admission.
    pub fn signature(mut self, signature: Option<String>) -> Self {
        self.metadata.signature = signature;
        self
    }

    /// Decode the service's immutable WIT once for RPC validation before provider execution.
    pub fn contract(self, binding: impl Into<String>, prepared: &[u8]) -> Self {
        let binding = binding.into();
        #[cfg(feature = "rpc")]
        {
            let mut service = self;
            service.implementation.contract = Some((|| {
                let contract = tembra_contracts::PreparedContract::decode(prepared)
                    .map_err(|error| Error::invalid("contract", error.to_string()))?;
                let signature = contract
                    .service_signatures()
                    .map_err(|error| Error::invalid("contract", error.to_string()))?
                    .remove(&binding)
                    .ok_or_else(|| Error::invalid("contract", "missing service signature"))?;
                Ok((binding, contract, signature))
            })());
            service
        }
        #[cfg(not(feature = "rpc"))]
        {
            let _ = (binding, prepared);
            self
        }
    }

    /// Make `T` the WIT state of this service. Each object's factory must declare it with
    /// [`Declaration::state`], or the object fails with `invalid/state`. The service keeps one
    /// contract for all its objects.
    pub fn state<T: crate::WitState>(mut self, contract: crate::StateContract) -> Self {
        self.implementation.state = Some(crate::wit_state::ServiceState::new::<T>(contract));
        self
    }

    /// Set the ownership policy and optional idle retention period.
    pub fn lifetime(mut self, lifetime: core::Lifetime, linger_ms: u32) -> Self {
        self.metadata.lifetime = lifetime;
        self.metadata.linger_ms = linger_ms;
        self
    }

    /// Bind one callback to typed local and portable entrypoints.
    pub fn method<A, R, F, Fut>(mut self, name: impl Into<String>, handle: F) -> Self
    where
        A: DeserializeOwned + 'static,
        R: Serialize + 'static,
        F: Fn(Rc<E>, Context, A) -> Fut + 'static,
        Fut: Future<Output = Result<R>> + 'static,
    {
        let name = name.into();
        let handle = Rc::new(handle);
        let portable = handle.clone();
        self.implementation.local.insert(
            name.clone(),
            Rc::new(move |environment, context, arguments| {
                let result = environment
                    .downcast::<E>()
                    .map_err(|_| type_error())
                    .and_then(|environment| {
                        let arguments = arguments.downcast::<A>().map_err(|_| type_error())?;
                        Ok(handle(environment, context, *arguments))
                    });
                async move { Ok(Box::new(result?.await?) as Box<dyn Any>) }.boxed_local()
            }),
        );
        self.implementation.portable.insert(
            name.clone(),
            Rc::new(move |environment, context, arguments: Payload| {
                let result = environment
                    .downcast::<E>()
                    .map_err(|_| type_error())
                    .and_then(|environment| {
                        // Serde methods take data only; capabilities are refused and closed.
                        let arguments =
                            serde_json::from_value(arguments.data_only()?).map_err(|error| {
                                Error::invalid(Reason::Arguments, error.to_string())
                            })?;
                        Ok(portable(environment, context, arguments))
                    });
                async move {
                    serde_json::to_value(result?.await?)
                        .map(|value| Payload::data(value).into())
                        .map_err(|error| Error::invalid(Reason::Result, error.to_string()))
                }
                .boxed_local()
            }),
        );
        self.metadata.methods.insert(name);
        self
    }

    /// Bind one callback to a typed local entrypoint, as [`Service::method`] does, and to a
    /// portable entrypoint that reads the arguments and writes the result with `codec` instead
    /// of serde. Local calls never run the codec.
    pub fn method_with<A, R, F, Fut>(
        mut self,
        name: impl Into<String>,
        handle: F,
        codec: Codec<A, R>,
    ) -> Self
    where
        A: 'static,
        R: 'static,
        F: Fn(Rc<E>, Context, A) -> Fut + 'static,
        Fut: Future<Output = Result<R>> + 'static,
    {
        let name = name.into();
        let handle = Rc::new(handle);
        let portable = handle.clone();
        let Codec { decode, encode } = codec;
        self.implementation.local.insert(
            name.clone(),
            Rc::new(move |environment, context, arguments| {
                let result = environment
                    .downcast::<E>()
                    .map_err(|_| type_error())
                    .and_then(|environment| {
                        let arguments = arguments.downcast::<A>().map_err(|_| type_error())?;
                        Ok(handle(environment, context, *arguments))
                    });
                async move { Ok(Box::new(result?.await?) as Box<dyn Any>) }.boxed_local()
            }),
        );
        self.implementation.portable.insert(
            name.clone(),
            Rc::new(move |environment, context, arguments: Payload| {
                let result = environment
                    .downcast::<E>()
                    .map_err(|_| type_error())
                    .and_then(|environment| {
                        // Codec methods take data only; capabilities are refused and closed.
                        let arguments = decode(arguments.data_only()?)
                            .map_err(|message| Error::invalid(Reason::Arguments, message))?;
                        Ok(portable(environment, context, arguments))
                    });
                async move {
                    encode(result?.await?)
                        .map(|value| Payload::data(value).into())
                        .map_err(|message| Error::invalid(Reason::Result, message))
                }
                .boxed_local()
            }),
        );
        self.metadata.methods.insert(name);
        self
    }
}

impl<E: 'static> Service<E> {
    /// Bind a host-local callback with typed Rust values and no portable entrypoint.
    ///
    /// The method exists only for callers in this process that hold the exact argument type, such
    /// as an executor's lifecycle adapter carrying owned host resources. Every portable access
    /// (`call_portable`, `Host::invoke_portable`, foreign hosts and isolated Orb references) is refused with
    /// [`Reason::LocalValue`] before the callback runs; no serde conversion is ever attempted.
    pub fn local_method<A, R, F, Fut>(mut self, name: impl Into<String>, handle: F) -> Self
    where
        A: 'static,
        R: 'static,
        F: Fn(Rc<E>, Context, A) -> Fut + 'static,
        Fut: Future<Output = Result<R>> + 'static,
    {
        let name = name.into();
        let handle = Rc::new(handle);
        self.implementation.local.insert(
            name.clone(),
            Rc::new(move |environment, context, arguments| {
                let result = environment
                    .downcast::<E>()
                    .map_err(|_| type_error())
                    .and_then(|environment| {
                        let arguments = arguments.downcast::<A>().map_err(|_| type_error())?;
                        Ok(handle(environment, context, *arguments))
                    });
                async move { Ok(Box::new(result?.await?) as Box<dyn Any>) }.boxed_local()
            }),
        );
        self.implementation.portable.remove(&name);
        self.metadata.methods.insert(name);
        self
    }
}

impl<E: 'static> Service<E> {
    /// Bind a portable-only callback that receives and returns the whole [`Payload`], including
    /// host-issued capabilities. It is the entrypoint for executors that issue resources. It has
    /// no typed local entrypoint, so [`crate::Reference::call`] refuses it.
    ///
    /// The callback returns a [`Payload`], or an [`Outcome`] when the call keeps physically
    /// working after its result (a stream's producer, for example).
    pub fn payload_method<F, Fut, R>(mut self, name: impl Into<String>, handle: F) -> Self
    where
        F: Fn(Rc<E>, Context, Payload) -> Fut + 'static,
        Fut: Future<Output = Result<R>> + 'static,
        R: Into<Outcome> + 'static,
    {
        let name = name.into();
        let handle = Rc::new(handle);
        self.implementation.portable.insert(
            name.clone(),
            Rc::new(move |environment, context, payload| {
                let result = environment
                    .downcast::<E>()
                    .map_err(|_| type_error())
                    .map(|environment| handle(environment, context, payload));
                async move { result?.await.map(Into::into) }.boxed_local()
            }),
        );
        self.implementation.local.remove(&name);
        self.metadata.methods.insert(name);
        self
    }
}

impl Implementation {
    /// Whether a method has only a typed local entrypoint.
    pub(crate) fn local_only(&self, method: &str) -> bool {
        self.local.contains_key(method) && !self.portable.contains_key(method)
    }
}

/// Report an argument or result type mismatch at native dispatch.
pub(crate) fn type_error() -> Error {
    Error::invalid(
        Reason::RustType,
        "native argument or result type does not match the method",
    )
}

/// The Orb that answers what a native Orb consumes from another: the name and API version it is
/// installed under. An Orb that `#[tembra::orb]` generates takes one per imported interface and
/// per hook it contributes to, as the fields of its `Providers`, which `orb(..)` requires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provider {
    /// The provider's Orb name.
    pub name: String,
    /// The API version the provider is installed at.
    pub api_version: u32,
}

impl Provider {
    /// The Orb `name` at `api_version`.
    pub fn new(name: impl Into<String>, api_version: u32) -> Self {
        Self {
            name: name.into(),
            api_version,
        }
    }
}

pub(crate) type OrbRetirement = Box<dyn FnOnce()>;

/// Native Orb declarations compile with the application and dispatch typed Rust callbacks.
pub struct Orb {
    pub(crate) metadata: core::Orb,
    pub(crate) factory: Factory,
    pub(crate) retirement: Option<OrbRetirement>,
    pub(crate) services: BTreeMap<String, Implementation>,
    pub(crate) hooks: BTreeMap<String, crate::hooks::Signature>,
    pub(crate) contributions: Vec<crate::hooks::Contribution>,
}

impl Orb {
    /// Create a native declaration with explicit identity and default options.
    pub fn new(name: impl Into<String>, api_version: u32) -> Self {
        Self {
            metadata: core::Orb::new(name, api_version),
            factory: Rc::new(|_| Ok(Rc::new(()) as Data)),
            retirement: None,
            services: BTreeMap::new(),
            hooks: BTreeMap::new(),
            contributions: Vec::new(),
        }
    }

    /// Inspect this Orb's declared services, signatures and requirements without installing it
    /// or running factories. Executable callbacks remain private.
    pub fn declaration(&self) -> &core::Orb {
        &self.metadata
    }

    /// Add an explicit versioned orb dependency.
    pub fn requires(mut self, requirement: core::Requirement) -> Self {
        self.metadata.requires.push(requirement);
        self.bind_hook_requirements();
        self
    }

    /// Mark an executor-backed orb whose every revision owns a private resource realm.
    pub fn isolated(mut self) -> Self {
        self.metadata.isolated = true;
        self
    }

    /// Release an isolated adapter after a revocation settles its complete revision.
    #[doc(hidden)]
    pub fn on_revoke(mut self, operation: impl FnOnce() + 'static) -> Self {
        self.retirement = Some(Box::new(operation));
        self
    }

    /// Attach a typed service and its callback implementation.
    pub fn service<E>(mut self, service: Service<E>) -> Self {
        self.services
            .insert(service.metadata.name.clone(), service.implementation);
        self.metadata.services.push(service.metadata);
        self
    }
}

impl Orb {
    /// Declare an orb-owned hook contract.
    pub fn hook<A: 'static, R: 'static>(mut self, hook: crate::Hook<A, R>) -> Self {
        if let Some(signature) = &hook.wit {
            self.metadata
                .hook_signatures
                .insert(hook.name.clone(), signature.clone());
        }
        self.hooks.insert(hook.name.clone(), hook.identity());
        self.metadata.hooks.insert(hook.name);
        self
    }

    /// Register a WIT-checked executor callback in the ordinary contribution plan.
    #[doc(hidden)]
    pub fn contribute_portable<F, Fut>(
        mut self,
        target: impl Into<String>,
        hook: impl Into<String>,
        signature: impl Into<String>,
        priority: i32,
        handle: F,
    ) -> Self
    where
        F: Fn(Context, Value) -> Fut + 'static,
        Fut: Future<Output = Result<Option<Value>>> + 'static,
    {
        self.contributions.push(crate::hooks::Contribution {
            target: target.into(),
            hook: hook.into(),
            priority,
            signature: crate::hooks::Signature {
                native: None,
                wit: Some(signature.into()),
            },
            local: None,
            portable: Rc::new(move |context, value| handle(context, value).boxed_local()),
        });
        self.bind_hook_requirements();
        self
    }

    /// Contribute a typed callback. External targets must also be listed in `requires`.
    /// Lower priorities run first; ties retain contribution registration order.
    pub fn contribute<A, R, F, Fut>(
        mut self,
        target: impl Into<String>,
        hook: &crate::Hook<A, R>,
        priority: i32,
        handle: F,
    ) -> Self
    where
        A: DeserializeOwned + 'static,
        R: 'static,
        F: Fn(Context, A) -> Fut + 'static,
        Fut: Future<Output = Result<R>> + 'static,
    {
        self.contributions
            .push(hook.contribution(target.into(), priority, handle));
        self.bind_hook_requirements();
        self
    }

    /// Keep WIT requirements in the kernel graph regardless of the builder's declaration order.
    fn bind_hook_requirements(&mut self) {
        for contribution in &self.contributions {
            let Some(signature) = &contribution.signature.wit else {
                continue;
            };
            for requirement in &mut self.metadata.requires {
                if requirement.orb == contribution.target
                    && requirement.hooks.contains(&contribution.hook)
                {
                    requirement
                        .hook_signatures
                        .entry(contribution.hook.clone())
                        .or_insert_with(|| signature.clone());
                }
            }
        }
    }
}

impl Orb {
    /// Create one shared environment for this orb and declare orb-owned resources and work.
    pub fn create<T: 'static>(
        mut self,
        create: impl Fn(Declaration) -> Result<T> + 'static,
    ) -> Self {
        self.factory = Rc::new(move |declaration| Ok(Rc::new(create(declaration)?) as Data));
        self
    }
}

impl<E: 'static> Service<E> {
    /// Restrict acquired references to the methods permitted for their principal.
    pub fn access(mut self, policy: impl Fn(&str) -> BTreeSet<String> + 'static) -> Self {
        self.implementation.access = Some(Rc::new(policy));
        self
    }
}

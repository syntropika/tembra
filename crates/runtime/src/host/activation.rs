//! Execute native factories and kernel-owned activation programs.

use super::*;
use crate::orb::{BeforeCreate, ServiceFactory};

impl Host {
    /// Retain delayed factory admission as part of object readiness and host shutdown.
    pub(super) fn activate_deferred(
        &self,
        acquired: &core::Acquisition,
        service: String,
        before: Option<BeforeCreate>,
    ) -> Result<()> {
        let object = acquired.object;
        let orb = acquired.orb;
        let host = self.clone();
        let receive = self.spawn(async move {
            let result = std::panic::AssertUnwindSafe(async {
                let permit = match before {
                    Some(before) => Some(before().await?),
                    None => None,
                };
                host.kernel().object_address(object)?;
                let scope = host.activate_async(object, orb, &service).await?;
                drop(permit);
                let program = host.kernel().activate_scope(scope)?;
                host.run(program)?.await
            })
            .catch_unwind()
            .await
            .unwrap_or_else(|_| {
                Err(Error::new(
                    core::Code::Unavailable,
                    "callback",
                    "activation preparation panicked",
                ))
            });
            if result.is_err() && host.kernel().object_address(object).is_ok() {
                host.kernel().fail(object)?;
            }
            host.flush();
            result
        })?;
        let ready = async move {
            receive
                .await
                .map_err(|_| Error::invalid(Reason::Executor, "activation preparation stopped"))?
        }
        .boxed_local()
        .shared();
        self.0.objects.borrow_mut().insert(
            object,
            Object {
                versions: BTreeMap::new(),
                activation: Some(ready),
            },
        );
        Ok(())
    }

    /// Used by a foreign language adapter after the shared kernel reserves the object.
    pub fn activate(&self, object: core::Id, orb: core::Id, service: &str) -> Result<core::Id> {
        if let Some(scope) = self.activated_scope(object, orb) {
            return Ok(scope);
        }
        let implementation = self.implementation(orb, service)?;
        let ServiceFactory::Sync(factory) = &implementation.factory else {
            return Err(Error::invalid(
                Reason::NativeService,
                "service activation must be awaited",
            ));
        };
        let declaration = self.object_declaration(object, orb, &implementation);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            factory(declaration.clone())
        }))
        .unwrap_or_else(|_| Err(factory_panicked()));
        self.finish_activation(declaration, implementation, result)
    }

    /// Await an asynchronous declaration, or activate a synchronous factory directly.
    pub(super) async fn activate_async(
        &self,
        object: core::Id,
        orb: core::Id,
        service: &str,
    ) -> Result<core::Id> {
        if let Some(scope) = self.activated_scope(object, orb) {
            return Ok(scope);
        }
        let implementation = self.implementation(orb, service)?;
        let ServiceFactory::Async(factory) = &implementation.factory else {
            return self.activate(object, orb, service);
        };
        let declaration = self.object_declaration(object, orb, &implementation);
        let result = std::panic::AssertUnwindSafe(async { factory(declaration.clone()).await })
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(factory_panicked()));
        self.finish_activation(declaration, implementation, result)
    }

    /// Read the scope of a version that has already declared its environment.
    fn activated_scope(&self, object: core::Id, orb: core::Id) -> Option<core::Id> {
        self.0
            .objects
            .borrow()
            .get(&object)?
            .versions
            .get(&orb)
            .map(|version| version.scope)
    }

    /// Select the implementation of this exact service version.
    pub(super) fn implementation(&self, orb: core::Id, service: &str) -> Result<Implementation> {
        self.0
            .orbs
            .borrow()
            .get(&orb)
            .and_then(|services| services.get(service))
            .cloned()
            .ok_or_else(|| Error::invalid(Reason::NativeService, service))
    }

    /// Start a declaration with the WIT state contract of the selected implementation.
    fn object_declaration(
        &self,
        object: core::Id,
        orb: core::Id,
        implementation: &Implementation,
    ) -> Declaration {
        let mut declaration = self.declaration(core::Owner::Object(object), orb);
        declaration.wit = implementation.state.clone();
        declaration
    }

    /// Seal the declaration and retain its scope so activation or cleanup can settle it.
    fn finish_activation(
        &self,
        declaration: Declaration,
        implementation: Implementation,
        result: Result<Data>,
    ) -> Result<core::Id> {
        let object = declaration.object;
        let orb = declaration.orb;
        let result = result.and_then(|environment| {
            if declaration.wit.is_some() && !declaration.has_state() {
                Err(Error::invalid(
                    Reason::State,
                    "the factory declared no WIT state",
                ))
            } else {
                Ok(environment)
            }
        });
        let parents = self
            .0
            .orb_scopes
            .borrow()
            .get(&orb)
            .copied()
            .into_iter()
            .collect();
        let scope = self.register_declaration(&declaration, parents)?;
        self.0
            .scope_objects
            .borrow_mut()
            .insert(scope, (object, orb));
        self.0
            .objects
            .borrow_mut()
            .entry(object)
            .or_insert_with(|| Object {
                versions: BTreeMap::new(),
                activation: None,
            })
            .versions
            .insert(
                orb,
                Environment {
                    environment: result.as_ref().cloned().unwrap_or_else(|_| Rc::new(())),
                    implementation,
                    scope,
                    issuer: Rc::default(),
                },
            );
        result?;
        Ok(scope)
    }

    /// Release native object storage after its scope cleanup settles.
    pub async fn dispose(&self, object: core::Id) -> Result<()> {
        let scopes = self.kernel().scopes_for_owner(core::Owner::Object(object));
        if scopes.is_empty() {
            // Its versions, and their native resources, drop outside the host's borrows.
            let removed = self.0.objects.borrow_mut().remove(&object);
            drop(removed);
            return Ok(());
        }
        let program = self.kernel().cleanup_scopes(scopes, None)?;
        self.run(program)?.await
    }
}

/// Report an author factory panic as a callback failure.
fn factory_panicked() -> Error {
    Error::new(
        core::Code::Unavailable,
        "callback",
        "service factory panicked",
    )
}

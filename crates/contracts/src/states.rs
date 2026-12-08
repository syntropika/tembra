//! Explicit, checked roles for service-owned typed state and its lifecycle callbacks.
use crate::{Error, Function, FunctionKind, Interface, Item, Kind, PreparedContract, Ty};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The artifact's declaration of one service's state interfaces.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StateRole {
    pub binding: String,
    pub init: String,
    /// Author-declared positive state data version, independent of the callback ABI.
    pub version: u32,
}

/// State callbacks and schema derived from checked WIT, never from supplied slot indexes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateBinding {
    pub binding: String,
    pub init: String,
    pub version: u32,
    pub schema: String,
    pub initial: u32,
    pub validate: u32,
    pub current: u32,
    pub read: u32,
    pub apply: u32,
}

impl PreparedContract {
    /// Check explicit state roles and retain their locally derived callback slots.
    pub fn with_states(mut self, roles: &BTreeMap<String, StateRole>) -> Result<Self, Error> {
        self.set_states(self.state_bindings(roles)?);
        Ok(self)
    }

    /// Find a checked state import by its world binding.
    pub fn state_for_binding(&self, binding: &str) -> Option<&StateBinding> {
        self.states()
            .values()
            .find(|state| state.binding == binding)
    }

    /// Whether this exported interface supplies checked state lifecycle callbacks.
    pub fn state_callback(&self, identity: &str) -> bool {
        self.states().values().any(|state| state.init == identity)
    }

    /// Derive every state role from synchronous, structurally checked WIT declarations.
    pub fn state_bindings(
        &self,
        roles: &BTreeMap<String, StateRole>,
    ) -> Result<BTreeMap<String, StateBinding>, Error> {
        let mut bindings = BTreeSet::new();
        let mut callbacks = BTreeSet::new();
        for (service, role) in roles {
            if crate::guest::reserved(&role.binding) || crate::guest::reserved(&role.init) {
                return Err(Error(
                    "typed state roles cannot redefine reserved kernel interfaces".into(),
                ));
            }
            if role.version == 0 {
                return Err(Error("typed state requires a positive data version".into()));
            }
            if !bindings.insert(&role.binding) || !callbacks.insert(&role.init) {
                return Err(Error(
                    "typed state interfaces cannot be reused by services".into(),
                ));
            }
            let exported = self.model().exports.iter().any(|entry| {
                !crate::lower::is_ingress(entry)
                    && matches!(&entry.item, Item::Interface(interface)
                        if interface.contract.as_deref() == Some(service)
                            && entry.key == *service && !interface.functions.is_empty())
            });
            if !exported
                || crate::guest::reserved(service)
                || callbacks.contains(service)
                || roles.values().any(|state| state.init == *service)
                || self.model().paired().contains(service)
            {
                return Err(Error(format!(
                    "{service}: typed state requires an exported service"
                )));
            }
            if self.references().contains_key(&role.binding) {
                return Err(Error(
                    "a state import cannot also be a reference view".into(),
                ));
            }
        }
        roles
            .iter()
            .map(|(service, role)| {
                self.state_binding(role)
                    .map(|state| (service.clone(), state))
                    .map_err(|error| Error(format!("state for {service}: {error}")))
            })
            .collect()
    }

    /// Check one complete state ABI, comparing independently copied types structurally.
    fn state_binding(&self, role: &StateRole) -> Result<StateBinding, Error> {
        let import = self.state_interface(&role.binding, false)?;
        let init = self.state_interface(&role.init, true)?;
        if !import.callable()
            || self.model().pairs(import)
            || import
                .contract
                .as_deref()
                .is_some_and(crate::guest::reserved)
        {
            return Err(Error(
                "typed state requires a callable import outside hooks and reserved interfaces"
                    .into(),
            ));
        }
        self.state_methods(import, &["current", "read", "apply"])?;
        self.state_methods(init, &["initial", "validate"])?;
        let initial = self.bind(&role.init, "initial", true)?;
        let validate = self.bind(&role.init, "validate", true)?;
        let current = self.bind(&role.binding, "current", false)?;
        let read = self.bind(&role.binding, "read", false)?;
        let apply = self.bind(&role.binding, "apply", false)?;
        let initial_fn = self.state_function(initial);
        self.state_arity(initial_fn, 0)?;
        let (value, initial_refusal) = self.state_outcome(initial_fn)?;
        let initial_cases = self.state_cases(initial_refusal, &["value", "rule"])?;
        for case in initial_cases {
            self.state_equal(case.ty.ok_or_else(invalid)?, Ty::String)?;
        }
        self.state_record(value)?;
        self.supported(value, 0)?;
        let validate_fn = self.state_function(validate);
        self.state_arity(validate_fn, 1)?;
        self.state_equal(value, validate_fn.params[0].ty)?;
        match self.state_kind(validate_fn.result.ok_or_else(invalid)?)? {
            Kind::Result {
                ok: None,
                err: Some(err),
            } => self.state_equal(*err, Ty::String)?,
            _ => return Err(invalid()),
        }
        let current_fn = self.state_function(current);
        self.state_arity(current_fn, 0)?;
        let (cursor, refusal) = self.state_outcome(current_fn)?;
        self.state_refusal(refusal)?;
        self.state_cursor(cursor)?;
        let read_fn = self.state_function(read);
        self.state_arity(read_fn, 0)?;
        let (snapshot, read_refusal) = self.state_outcome(read_fn)?;
        self.state_equal(refusal, read_refusal)?;
        self.state_snapshot(snapshot, cursor, value)?;
        let apply_fn = self.state_function(apply);
        self.state_arity(apply_fn, 2)?;
        let (commit, apply_refusal) = self.state_outcome(apply_fn)?;
        self.state_equal(refusal, apply_refusal)?;
        self.state_equal(cursor, apply_fn.params[0].ty)?;
        self.state_patch_shape(value, apply_fn.params[1].ty)?;
        let cases = self.state_cases(commit, &["stored", "retained"])?;
        self.state_equal(cursor, cases[0].ty.ok_or_else(invalid)?)?;
        self.state_equal(snapshot, cases[1].ty.ok_or_else(invalid)?)?;
        Ok(StateBinding {
            binding: role.binding.clone(),
            init: role.init.clone(),
            version: role.version,
            schema: self.function_signature(&role.init, "initial", true)?,
            initial,
            validate,
            current,
            read,
            apply,
        })
    }

    /// Resolve a role's exact interface without accepting export aliases.
    fn state_interface(&self, identity: &str, exports: bool) -> Result<&Interface, Error> {
        self.side(exports)
            .iter()
            .find_map(|entry| match &entry.item {
                Item::Interface(interface)
                    if entry.key == identity
                        && (!exports || interface.contract.as_deref() == Some(identity)) =>
                {
                    Some(interface)
                }
                _ => None,
            })
            .ok_or_else(invalid)
    }

    /// Require exactly the named synchronous freestanding callbacks and no resources.
    fn state_methods(&self, interface: &Interface, names: &[&str]) -> Result<(), Error> {
        if !interface.resources.is_empty()
            || interface.functions.len() != names.len()
            || interface.functions.iter().any(|function| {
                function.kind != FunctionKind::Freestanding
                    || !names.contains(&function.name.as_str())
            })
        {
            return Err(invalid());
        }
        Ok(())
    }

    /// The checked type of one service's state value, returned on successful initialization.
    pub(crate) fn state_value(&self, state: &StateBinding) -> Result<Ty, Error> {
        let slot = self
            .slots()
            .get(state.initial as usize)
            .copied()
            .ok_or_else(invalid)?;
        self.state_outcome(self.function(slot))
            .map(|(value, _)| value)
    }

    /// Read a callback only after deriving its slot with `bind`.
    pub(crate) fn state_function(&self, slot: u32) -> &Function {
        self.function(self.slots()[slot as usize])
    }

    /// Refuse a forged binding before any supplied callback index is used.
    pub(crate) fn checked_state(&self, state: &StateBinding) -> Result<(), Error> {
        if self.states().values().any(|checked| checked == state) {
            Ok(())
        } else {
            Err(Error(
                "state binding does not belong to this prepared contract".into(),
            ))
        }
    }
}

/// Report one stable error for malformed state ABI shapes.
pub(crate) fn invalid() -> Error {
    Error("typed state interfaces do not match ABI version 2".into())
}

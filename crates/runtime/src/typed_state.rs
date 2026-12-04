//! One checked state contract shared by native declarations and component adapters.
use crate::{Error, Result, core};
use serde_json::Value;
use std::collections::BTreeMap;
use tembra_contracts::{PreparedContract, StateBinding, StateRole};

#[derive(Clone)]
pub struct TypedStateContract {
    contract: PreparedContract,
    binding: StateBinding,
}

impl TypedStateContract {
    /// Resolve generated roles from prepared bytes and check their actual WIT shapes.
    pub fn new(
        bytes: &[u8],
        service: &str,
        binding: &str,
        init: &str,
        version: u32,
    ) -> Result<Self> {
        let contract = PreparedContract::decode(bytes).map_err(invalid)?;
        let roles = BTreeMap::from([(
            service.to_owned(),
            StateRole {
                binding: binding.into(),
                init: init.into(),
                version,
            },
        )]);
        Self::from_prepared(contract.with_states(&roles).map_err(invalid)?, service)
    }

    /// Use a state role already checked while preparing an artifact.
    pub fn from_prepared(contract: PreparedContract, service: &str) -> Result<Self> {
        let binding = contract.states().get(service).cloned().ok_or_else(|| {
            Error::invalid(core::Reason::State, "service has no checked state role")
        })?;
        Ok(Self { contract, binding })
    }

    /// Read the immutable structural identity of the state.
    pub fn schema(&self) -> &str {
        &self.binding.schema
    }

    /// Read the state ABI version.
    pub fn version(&self) -> u32 {
        self.binding.version
    }

    /// Read the checked function slots.
    pub fn binding(&self) -> &StateBinding {
        &self.binding
    }

    /// Read the prepared contract used by this codec.
    pub fn contract(&self) -> &PreparedContract {
        &self.contract
    }

    /// Validate native values without passing through JSON text.
    pub fn validate(&self, value: &Value) -> Result<()> {
        self.contract
            .validate_slot(self.binding.initial, false, value)
            .map_err(invalid)
    }

    /// Encode exact native integers as canonical wire decimal strings.
    pub fn to_wire(&self, value: Value) -> Result<Value> {
        self.contract
            .to_wire(self.binding.initial, false, value)
            .map_err(invalid)
    }

    /// Decode canonical wire values without rounding integers.
    pub fn from_wire(&self, value: Value) -> Result<Value> {
        self.contract
            .from_wire(self.binding.initial, false, value)
            .map_err(invalid)
    }

    /// Project state into the established portable bigint envelope.
    pub fn portable(&self, value: &Value) -> Result<Value> {
        self.contract
            .state_to_portable(&self.binding, value)
            .map_err(invalid)
    }

    /// Apply a checked patch to a native snapshot.
    pub fn apply_patch(&self, value: &Value, patch: &Value) -> Result<Value> {
        self.contract
            .apply_state_patch(&self.binding, value, patch)
            .map_err(invalid)
    }
}

/// Classify contract failures as invalid state data.
fn invalid(error: tembra_contracts::Error) -> Error {
    Error::invalid(core::Reason::State, error.to_string())
}

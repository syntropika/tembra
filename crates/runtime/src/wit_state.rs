//! WIT state: the checked contract of one service's state role and the Rust values that are
//! that state. Native declarations and component adapters share this one path.
use crate::{Error, Result, core};
use serde_json::Value;
use std::{
    any::{Any, TypeId},
    collections::BTreeMap,
    rc::Rc,
};
use tembra_contracts::{
    CheckedStatePatch, PreparedContract, StateBinding, StateFieldChange, StateRole,
};

/// The checked state role of one service: the prepared contract and its state binding.
#[derive(Clone)]
pub struct StateContract {
    contract: PreparedContract,
    binding: StateBinding,
}

/// A Rust value that is the WIT state of one service. `#[state]` implements it.
///
/// The runtime stores the value itself. It checks hand-written encoders on admission and
/// encodes retained values for portable reads and for readers of another Rust type.
pub trait WitState: Sized + 'static {
    /// Whether this codec guarantees the WIT shape after normalization. Generated codecs
    /// derive this guarantee from the service's schema.
    #[doc(hidden)]
    const CHECKED_SHAPE: bool = false;

    /// Write the canonical WIT value that the contract checks: exact integers, WIT field names.
    fn encode(&self) -> Result<Value>;

    /// Read a canonical WIT value. Refuse every other shape with `invalid/state`.
    fn decode(value: Value) -> Result<Self>;

    /// Copy the value for one change. Author types need no `Clone`.
    fn duplicate(&self) -> Self;

    /// Apply the WIT value rules in place: refuse a non-finite float with `invalid/state`, and
    /// store negative zero as zero.
    fn normalize(&mut self, contract: &StateContract) -> Result<()>;

    /// Apply the owner's rule. Refuse with `invalid/state_validation`.
    fn validate(&self, contract: &StateContract) -> Result<()>;
}

/// How a retained WIT state value writes its canonical and portable forms.
#[derive(Clone)]
pub(crate) struct WitCodec {
    pub encode: fn(&dyn Any) -> Result<Value>,
    pub contract: Rc<StateContract>,
}

impl WitCodec {
    /// The codec of values of type `T` under `contract`.
    pub fn of<T: WitState>(contract: Rc<StateContract>) -> Self {
        Self {
            encode: encode_any::<T>,
            contract,
        }
    }
}

/// The WIT state of one service: the Rust type its objects store and the contract that checks it.
#[derive(Clone)]
pub(crate) struct ServiceState {
    type_id: TypeId,
    contract: Rc<StateContract>,
}

impl ServiceState {
    /// Bind values of type `T` to `contract`.
    pub fn new<T: WitState>(contract: StateContract) -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            contract: Rc::new(contract),
        }
    }

    /// The contract, when `T` is the service's state type. Refuse another type with
    /// `invalid/state_type`.
    pub fn contract<T: WitState>(&self) -> Result<&Rc<StateContract>> {
        if self.type_id == TypeId::of::<T>() {
            Ok(&self.contract)
        } else {
            Err(Error::invalid(
                core::Reason::StateType,
                "the service declares another WIT state type",
            ))
        }
    }
}

/// Encode a retained value whose type the codec names.
fn encode_any<T: WitState>(value: &dyn Any) -> Result<Value> {
    value
        .downcast_ref::<T>()
        .ok_or_else(crate::orb::type_error)?
        .encode()
}

impl StateContract {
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

    /// Read the author-declared state data version.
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
            .validate_state(&self.binding, value)
            .map_err(invalid)
    }

    /// Encode exact native integers as canonical wire decimal strings.
    pub fn to_wire(&self, value: Value) -> Result<Value> {
        self.contract
            .state_to_wire(&self.binding, value)
            .map_err(invalid)
    }

    /// Decode canonical wire values without rounding integers.
    pub fn from_wire(&self, value: Value) -> Result<Value> {
        self.contract
            .state_from_wire(&self.binding, value)
            .map_err(invalid)
    }

    /// Project state into the established portable bigint envelope.
    pub fn portable(&self, value: Value) -> Result<Value> {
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

    /// Apply a wire patch to a canonical value. The state handle checks the candidate.
    pub fn patch_candidate(&self, value: &Value, patch: Value) -> Result<Value> {
        let patch = self
            .contract
            .state_patch_from_wire(&self.binding, patch)
            .map_err(invalid)?;
        let checked = self
            .contract
            .prepare_state_patch(&self.binding, &patch)
            .map_err(invalid)?;
        patch_candidate(value, &checked)
    }
}

/// Classify contract failures as invalid state data.
fn invalid(error: tembra_contracts::Error) -> Error {
    Error::invalid(core::Reason::State, error.to_string())
}

/// Apply checked deltas to an immutable retained snapshot without rescanning untouched values.
fn patch_candidate(value: &Value, patch: &CheckedStatePatch<'_>) -> Result<Value> {
    for (name, change) in patch.changes() {
        if let StateFieldChange::Update(entries) = change {
            let list = value
                .get(name)
                .and_then(Value::as_array)
                .ok_or_else(malformed)?;
            if entries.iter().any(|(index, _)| *index >= list.len()) {
                return Err(Error::invalid(
                    core::Reason::State,
                    "state list update index is out of range",
                ));
            }
        }
    }
    let mut candidate = value.clone();
    let fields = candidate.as_object_mut().ok_or_else(malformed)?;
    for (name, change) in patch.changes() {
        let field = fields.get_mut(*name).ok_or_else(malformed)?;
        match change {
            StateFieldChange::Set(value) => *field = (*value).clone(),
            StateFieldChange::Update(entries) => {
                let list = field.as_array_mut().ok_or_else(malformed)?;
                for (index, value) in entries {
                    list[*index] = (*value).clone();
                }
            }
        }
    }
    Ok(candidate)
}

/// Refuse an inconsistent retained snapshot without exposing unchecked application publicly.
fn malformed() -> Error {
    Error::invalid(
        core::Reason::State,
        "retained state differs from its checked patch shape",
    )
}

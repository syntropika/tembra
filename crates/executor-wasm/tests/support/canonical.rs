//! Read WIT state in its canonical form, whatever Rust type or component stores it.
use serde_json::Value;
use tembra::{Result, StateContract, WitState};

/// The canonical WIT value of a state, which a test compares with JSON.
pub struct Canonical(pub Value);

impl WitState for Canonical {
    fn encode(&self) -> Result<Value> {
        Ok(self.0.clone())
    }

    fn decode(value: Value) -> Result<Self> {
        Ok(Self(value))
    }

    fn duplicate(&self) -> Self {
        Self(self.0.clone())
    }

    fn normalize(&mut self, _: &StateContract) -> Result<()> {
        Ok(())
    }

    fn validate(&self, contract: &StateContract) -> Result<()> {
        contract.validate(&self.0)
    }
}

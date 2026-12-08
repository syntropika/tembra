use serde_json::Value;
use tembra::{Declaration, Result, State, StateContract, WitState, contracts::Contract};

/// The WIT state record of the RPC counter, which serde writes in its canonical form.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Counter {
    pub count: i32,
    pub started: bool,
    pub blob: String,
    pub owner_id: u64,
}

impl Counter {
    /// A counter at `count` that holds `text`.
    pub fn new(count: i32, text: &str) -> Self {
        Self {
            count,
            started: false,
            blob: text.to_owned(),
            owner_id: u64::MAX,
        }
    }
}

impl WitState for Counter {
    fn encode(&self) -> Result<Value> {
        serde_json::to_value(self)
            .map_err(|error| tembra::Error::invalid("state", error.to_string()))
    }

    fn decode(value: Value) -> Result<Self> {
        serde_json::from_value(value)
            .map_err(|error| tembra::Error::invalid("state", error.to_string()))
    }

    fn duplicate(&self) -> Self {
        self.clone()
    }

    fn normalize(&mut self, _: &StateContract) -> Result<()> {
        Ok(())
    }

    fn validate(&self, _: &StateContract) -> Result<()> {
        Ok(())
    }
}

/// The checked state role of the RPC counter.
pub fn contract() -> StateContract {
    let contract = Contract::from_source(
        "rpc-state.wit",
        include_str!("rpc-state.wit"),
        Some("provider"),
    )
    .unwrap();
    StateContract::from_prepared(contract.prepared().clone(), "example:rpc/counter@1.0.0").unwrap()
}

/// Declare the counter state of an object whose service has [`contract`].
pub fn state(declaration: &Declaration, count: i32, text: &str) -> Result<State<Counter>> {
    declaration.state(Counter::new(count, text))
}

use serde_json::{Value, json};
use tembra::{Declaration, State, TypedStateContract, contracts::Contract};

/// Make a checked state for reference and RPC lifecycle tests.
pub fn state(declaration: &Declaration, count: i32, text: &str) -> tembra::Result<State<Value>> {
    let contract = Contract::from_source(
        "rpc-state.wit",
        include_str!("rpc-state.wit"),
        Some("provider"),
    )
    .unwrap();
    let schema = TypedStateContract::from_prepared(
        contract.prepared().clone(),
        "example:rpc/counter@1.0.0",
    )?;
    declaration.typed_state(snapshot(count, text), schema, |_| Ok(()))
}

/// Match the WIT state record used by the native RPC example.
pub fn snapshot(count: i32, text: &str) -> Value {
    json!({"count": count, "started": false, "blob": text, "ownerId": u64::MAX})
}

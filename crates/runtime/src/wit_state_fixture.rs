//! A small parser-free WIT model and two Rust types of its state, for runtime state tests.
use crate::{Error, Result, StateContract, WitState, core};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::BTreeMap;
use tembra_contracts::{
    Case, Entry, Field, Function, FunctionKind, Interface, Item, Kind, Model, PreparedContract,
    StateRole, Ty,
};

const SERVICE: &str = "test:patch/counter@1.0.0";
const BINDING: &str = "test:patch/state-counter@1.0.0";
const INIT: &str = "test:patch/state-counter-init@1.0.0";

/// Construct a parser-free state contract with one scalar and one indexed list.
pub(crate) fn contract(count: Ty, version: u32) -> StateContract {
    let fields = |fields: &[(&str, Ty)]| {
        fields
            .iter()
            .map(|(name, ty)| Field {
                name: (*name).into(),
                ty: *ty,
            })
            .collect()
    };
    let cases = |cases: &[(&str, Option<Ty>)]| {
        Kind::Variant(
            cases
                .iter()
                .map(|(name, ty)| Case {
                    name: (*name).into(),
                    ty: *ty,
                })
                .collect(),
        )
    };
    let function = |name: &str, params: &[(&str, Ty)], result: Option<Ty>| Function {
        name: name.into(),
        kind: FunctionKind::Freestanding,
        params: fields(params),
        result,
    };
    let interface = |identity: &str, functions: Vec<Function>| Entry {
        key: identity.into(),
        item: Item::Interface(Interface {
            contract: Some(identity.into()),
            name: Some(
                identity
                    .split('/')
                    .nth(1)
                    .unwrap()
                    .split('@')
                    .next()
                    .unwrap()
                    .into(),
            ),
            resources: BTreeMap::new(),
            explicit: true,
            functions,
        }),
    };
    let model = Model {
        world: "orb".into(),
        package: Some("test:patch@1.0.0".into()),
        types: vec![
            Kind::List(Ty::U32),
            Kind::Record(fields(&[("count", count), ("items", Ty::Ref(0))])),
            Kind::Record(fields(&[("owner", Ty::U64), ("revision", Ty::U64)])),
            Kind::Record(fields(&[("cursor", Ty::Ref(2)), ("value", Ty::Ref(1))])),
            cases(&[("keep", None), ("set", Some(count))]),
            Kind::Record(fields(&[("index", Ty::U32), ("value", Ty::U32)])),
            Kind::List(Ty::Ref(5)),
            cases(&[
                ("keep", None),
                ("replace", Some(Ty::Ref(0))),
                ("update", Some(Ty::Ref(6))),
            ]),
            Kind::Record(fields(&[("count", Ty::Ref(4)), ("items", Ty::Ref(7))])),
            cases(&[("stored", Some(Ty::Ref(2))), ("retained", Some(Ty::Ref(3)))]),
            Kind::Result {
                ok: None,
                err: Some(Ty::String),
            },
            Kind::Record(fields(&[
                ("code", Ty::String),
                ("reason", Ty::String),
                ("message", Ty::String),
            ])),
            cases(&[
                ("outside", None),
                ("cancelled", None),
                ("unavailable", Some(Ty::Ref(11))),
            ]),
            Kind::Result {
                ok: Some(Ty::Ref(2)),
                err: Some(Ty::Ref(12)),
            },
            Kind::Result {
                ok: Some(Ty::Ref(3)),
                err: Some(Ty::Ref(12)),
            },
            Kind::Result {
                ok: Some(Ty::Ref(9)),
                err: Some(Ty::Ref(12)),
            },
            cases(&[("value", Some(Ty::String)), ("rule", Some(Ty::String))]),
            Kind::Result {
                ok: Some(Ty::Ref(1)),
                err: Some(Ty::Ref(16)),
            },
        ],
        imports: vec![interface(
            BINDING,
            vec![
                function("current", &[], Some(Ty::Ref(13))),
                function("read", &[], Some(Ty::Ref(14))),
                function(
                    "apply",
                    &[("expected", Ty::Ref(2)), ("change", Ty::Ref(8))],
                    Some(Ty::Ref(15)),
                ),
            ],
        )],
        exports: vec![
            interface(
                INIT,
                vec![
                    function("initial", &[], Some(Ty::Ref(17))),
                    function("validate", &[("value", Ty::Ref(1))], Some(Ty::Ref(10))),
                ],
            ),
            interface(SERVICE, vec![function("read", &[], None)]),
        ],
    };
    let prepared = PreparedContract::new(model)
        .unwrap()
        .with_states(
            &[(
                SERVICE.into(),
                StateRole {
                    binding: BINDING.into(),
                    init: INIT.into(),
                    version,
                },
            )]
            .into(),
        )
        .unwrap();
    StateContract::from_prepared(prepared, SERVICE).unwrap()
}

thread_local! {
    static CHECKS: Cell<usize> = const { Cell::new(0) };
}

/// How many times this thread ran the owner's rule of a fixture state.
pub(crate) fn checks() -> usize {
    CHECKS.with(Cell::get)
}

/// Forget the rule runs of this thread.
pub(crate) fn reset_checks() {
    CHECKS.with(|checks| checks.set(0));
}

/// The owner's rule of both fixture types: it refuses a count of nine.
fn rule(count: u64) -> Result<()> {
    CHECKS.with(|checks| checks.set(checks.get() + 1));
    if count == 9 {
        return Err(Error::invalid(
            core::Reason::StateValidation,
            "count was refused",
        ));
    }
    Ok(())
}

/// The state of [`contract`] with a `u32` count, as a Rust record.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Counter {
    pub count: u32,
    pub items: Vec<u32>,
}

impl Counter {
    pub(crate) const WRONG_FIELD: u32 = u32::MAX;
}

impl WitState for Counter {
    fn encode(&self) -> Result<Value> {
        let field = if self.count == Self::WRONG_FIELD {
            "wrong"
        } else {
            "count"
        };
        Ok(json!({(field): self.count, "items": self.items}))
    }

    fn decode(value: Value) -> Result<Self> {
        serde_json::from_value::<(u32, Vec<u32>)>(json!([value["count"], value["items"]]))
            .map(|(count, items)| Self { count, items })
            .map_err(|error| Error::invalid(core::Reason::State, error.to_string()))
    }

    fn duplicate(&self) -> Self {
        self.clone()
    }

    fn normalize(&mut self, _: &StateContract) -> Result<()> {
        Ok(())
    }

    fn validate(&self, _: &StateContract) -> Result<()> {
        rule(self.count.into())
    }
}

/// The state of [`contract`] as its canonical WIT value, as a component adapter keeps it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Wire(pub Value);

impl WitState for Wire {
    fn encode(&self) -> Result<Value> {
        Ok(self.0.clone())
    }

    fn decode(value: Value) -> Result<Self> {
        Ok(Self(value))
    }

    fn duplicate(&self) -> Self {
        self.clone()
    }

    fn normalize(&mut self, _: &StateContract) -> Result<()> {
        Ok(())
    }

    fn validate(&self, contract: &StateContract) -> Result<()> {
        contract.validate(&self.0)?;
        rule(self.0["count"].as_u64().unwrap_or_default())
    }
}

//! A small parser-free WIT model for guarded runtime patch tests.
use crate::TypedStateContract;
use std::collections::BTreeMap;
use tembra_contracts::{
    Case, Entry, Field, Function, FunctionKind, Interface, Item, Kind, Model, PreparedContract,
    StateRole, Ty,
};

const SERVICE: &str = "test:patch/counter@1.0.0";
const BINDING: &str = "test:patch/state-counter@1.0.0";
const INIT: &str = "test:patch/state-counter-init@1.0.0";

/// Construct a parser-free state contract with one scalar and one indexed list.
pub(super) fn contract(count: Ty, version: u32) -> TypedStateContract {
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
        ],
        imports: vec![interface(
            BINDING,
            vec![
                function("current", &[], Some(Ty::Ref(2))),
                function("read", &[], Some(Ty::Ref(3))),
                function(
                    "apply",
                    &[("expected", Ty::Ref(2)), ("change", Ty::Ref(8))],
                    Some(Ty::Ref(9)),
                ),
            ],
        )],
        exports: vec![
            interface(
                INIT,
                vec![
                    function("initial", &[], Some(Ty::Ref(1))),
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
    TypedStateContract::from_prepared(prepared, SERVICE).unwrap()
}

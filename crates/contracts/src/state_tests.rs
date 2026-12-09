//! WIT state roles, exact values, patch atomicity and compact artifact compatibility.
use crate::{
    Artifact, Binding, ComponentRoles, Contract, PreparedComponent, PreparedContract, StateRole,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const SERVICE: &str = "test:wire/counter@1.0.0";
const BINDING: &str = "test:wire/state-counter@1.0.0";
const INIT: &str = "test:wire/state-counter-init@1.0.0";
const WIT: &str = r#"
package test:wire@1.0.0;
interface state-counter {
  record counter-state { total: u64, debt: s64, title: option<string>, entries: list<u64>, ratio: f64 }
  record cursor { owner: u64, revision: u64 }
  record snapshot { cursor: cursor, value: counter-state }
  variant total-change { keep, set(u64) }
  variant debt-change { keep, set(s64) }
  variant title-change { keep, set(option<string>) }
  record entry-change { index: u32, value: u64 }
  variant entries-change { keep, replace(list<u64>), update(list<entry-change>) }
  variant ratio-change { keep, set(f64) }
  record patch { total: total-change, debt: debt-change, title: title-change, entries: entries-change, ratio: ratio-change }
  variant commit { stored(cursor), retained(snapshot) }
  record failure { code: string, reason: string, message: string }
  variant refusal { outside, cancelled, unavailable(failure) }
  current: func() -> result<cursor, refusal>;
  read: func() -> result<snapshot, refusal>;
  apply: func(expected: cursor, change: patch) -> result<commit, refusal>;
}
interface state-counter-init {
  use state-counter.{counter-state};
  variant initial-refusal { value(string), rule(string) }
  initial: func() -> result<counter-state, initial-refusal>;
  validate: func(value: counter-state) -> result<_, string>;
}
interface counter { add: func(amount: u32) -> u32; }
world orb { import state-counter; export state-counter-init; export counter; }
"#;

/// Declare a state role only by its two real interfaces and ABI version.
fn roles() -> ComponentRoles {
    ComponentRoles {
        states: [(
            SERVICE.into(),
            StateRole {
                binding: BINDING.into(),
                init: INIT.into(),
                version: 1,
            },
        )]
        .into(),
        ..Default::default()
    }
}

/// Prepare the same checked model used by packaged artifacts.
fn prepared(source: &str) -> PreparedContract {
    let contract = Contract::from_source("state.wit", source, Some("orb")).unwrap();
    contract.check_roles(&roles()).unwrap();
    PreparedContract::decode(&std::ops::Deref::deref(&contract).encode())
        .unwrap()
        .with_states(&roles().states)
        .unwrap()
}

/// A native state includes both exact integer extremes and an absent optional field.
fn value() -> Value {
    json!({"total":u64::MAX,"debt":i64::MIN,"title":null,"entries":[1,u64::MAX],"ratio":0.5})
}

/// Preserve every field unless a case changes it explicitly.
fn keep() -> Value {
    json!({"total":{"tag":"keep"},"debt":{"tag":"keep"},"title":{"tag":"keep"},"entries":{"tag":"keep"},"ratio":{"tag":"keep"}})
}

#[test]
fn the_selected_wit_world_carries_checked_state_roles() {
    let role = format!(
        "/// @tembra-state {SERVICE} {}\n",
        serde_json::to_string(&roles().states[SERVICE]).unwrap()
    );
    let parse = |annotation: &str| {
        let source = WIT.replace("world orb", &format!("{annotation}world orb"));
        Contract::from_source("state.wit", &source, Some("orb"))
    };
    let contract = parse(&role).unwrap();
    let state = &contract.states()[SERVICE];
    assert_eq!(state.binding, BINDING);
    assert_eq!(state.init, INIT);
    assert_eq!(state.version, 1);
    assert!(
        parse(&role.repeat(2))
            .err()
            .unwrap()
            .0
            .contains("duplicate")
    );
    let invalid = role.replace(BINDING, "test:wire/missing@1.0.0");
    assert!(parse(&invalid).err().unwrap().0.contains(SERVICE));
}

#[test]
fn typed_roles_bind_without_providers_and_hide_callbacks() {
    let contract = prepared(WIT);
    let providers = contract
        .providers(&BTreeMap::new(), &Default::default())
        .unwrap();
    assert_eq!(providers[BINDING], Binding::Kernel);
    let plan = contract.plan("typed", 1, &providers).unwrap();
    assert_eq!(plan.orb.services.len(), 1);
    assert_eq!(plan.orb.services[0].name, format!("typed::{SERVICE}"));
    assert!(plan.orb.requires.is_empty());
    assert_eq!(contract.describe()["states"][SERVICE]["binding"], BINDING);
    assert!(
        contract
            .plan(
                "typed",
                1,
                &[(
                    BINDING.into(),
                    Binding::Orb {
                        name: "other".into(),
                        api_version: 1
                    }
                )]
                .into()
            )
            .is_err()
    );
    let unmarked = PreparedContract::decode(&contract.encode()).unwrap();
    assert!(
        unmarked
            .providers(&BTreeMap::new(), &Default::default())
            .is_err()
    );
}

#[test]
fn state_codecs_preserve_exact_integers_and_numeric_strings() {
    let contract = prepared(WIT);
    let state = &contract.states()[SERVICE];
    let mut native = value();
    native["title"] = "18446744073709551615".into();
    let wire = contract.state_to_wire(state, native.clone()).unwrap();
    assert_eq!(wire["total"], u64::MAX.to_string());
    assert_eq!(wire["debt"], i64::MIN.to_string());
    assert_eq!(wire["title"], native["title"]);
    assert_eq!(
        contract.state_from_wire(state, wire.clone()).unwrap(),
        native
    );
    let portable = contract.state_to_portable(state, native.clone()).unwrap();
    assert_eq!(
        portable["total"],
        json!({"$tembra":["bigint",u64::MAX.to_string()]})
    );
    assert_eq!(portable["title"], native["title"]);
    assert_eq!(
        contract.state_from_portable(state, &portable).unwrap(),
        native
    );
    let response: Value = serde_json::from_str(&contract.request(
        &json!({"kind":"state","service":SERVICE,"action":"portable","value":wire}).to_string(),
    ))
    .unwrap();
    assert_eq!(response["ok"], portable);
    let mut malformed = portable;
    malformed["total"] = json!({"$tembra":["bigint","01"]});
    assert!(contract.state_from_portable(state, &malformed).is_err());
}

#[test]
fn patches_distinguish_keep_clear_replace_and_indexed_update() {
    let contract = prepared(WIT);
    let state = &contract.states()[SERVICE];
    let mut native = value();
    native["title"] = "present".into();
    assert_eq!(
        contract.apply_state_patch(state, &native, &keep()).unwrap(),
        native
    );
    let mut patch = keep();
    patch["title"] = json!({"tag":"set","val":null});
    patch["entries"] = json!({"tag":"update","val":[{"index":1,"value":7}]});
    let next = contract.apply_state_patch(state, &native, &patch).unwrap();
    assert!(next["title"].is_null());
    assert_eq!(next["entries"], json!([1, 7]));
    assert_eq!(native["entries"], json!([1, u64::MAX]));
    patch["entries"] = json!({"tag":"replace","val":[]});
    assert_eq!(
        contract.apply_state_patch(state, &native, &patch).unwrap()["entries"],
        json!([])
    );
    for entries in [
        json!([{"index":0,"value":1},{"index":0,"value":2}]),
        json!([{"index":2,"value":1}]),
    ] {
        patch["entries"] = json!({"tag":"update","val":entries});
        assert!(contract.apply_state_patch(state, &native, &patch).is_err());
    }
    patch = keep();
    patch["total"] = json!({"tag":"set","val":"18446744073709551615"});
    assert!(contract.apply_state_patch(state, &native, &patch).is_err());
}

#[test]
fn schema_identity_expands_aliases_and_ignores_package_and_type_order() {
    let one = prepared(WIT);
    let source = WIT
        .replace(
            "record counter-state {",
            "type amount = u64; record unused { ignored: string } record counter-state {",
        )
        .replace("total: u64", "total: amount");
    let two = prepared(&source);
    assert_eq!(one.states()[SERVICE].schema, two.states()[SERVICE].schema);
    let changed = prepared(
        &WIT.replace("total: u64", "total: s64")
            .replace("set(u64)", "set(s64)"),
    );
    assert_ne!(
        one.states()[SERVICE].schema,
        changed.states()[SERVICE].schema
    );
}

#[test]
fn malformed_roles_and_callback_shapes_are_refused() {
    for source in [
        WIT.replace("current: func()", "current: async func()"),
        WIT.replace("world orb { import state-counter;", "world orb {"),
        WIT.replace("revision: u64", "revision: u32"),
        WIT.replace(
            "validate: func(value: counter-state)",
            "validate: func(value: string)",
        ),
        WIT.replace("set(option<string>)", "set(string)"),
        WIT.replace("index: u32", "index: u64"),
        WIT.replace("retained(snapshot)", "retained(counter-state)"),
        WIT.replace("option<string>", "option<option<string>>"),
        WIT.replace(
            "current: func() -> result<cursor, refusal>",
            "current: func() -> cursor",
        ),
        WIT.replace(
            "read: func() -> result<snapshot, refusal>",
            "read: func() -> snapshot",
        ),
        WIT.replace(
            "apply: func(expected: cursor, change: patch) -> result<commit, refusal>",
            "apply: func(expected: cursor, change: patch) -> commit",
        ),
        WIT.replace(
            "initial: func() -> result<counter-state, initial-refusal>",
            "initial: func() -> counter-state",
        ),
        WIT.replace(
            "initial: func() -> result<counter-state, initial-refusal>",
            "initial: func() -> result<counter-state, string>",
        ),
        WIT.replace("cancelled, unavailable(failure)", "unavailable(failure)"),
        WIT.replace("unavailable(failure) }", "unavailable }"),
        WIT.replace("unavailable(failure) }", "unavailable(string) }"),
        WIT.replace("value(string), rule(string)", "value(string), rule(u32)"),
    ] {
        let contract = Contract::from_source("invalid.wit", &source, Some("orb")).unwrap();
        assert!(contract.check_roles(&roles()).is_err(), "{source}");
    }
    let contract = prepared(WIT);
    let mut roles_map = roles();
    roles_map.states.get_mut(SERVICE).unwrap().version = 0;
    assert!(contract.clone().with_states(&roles_map.states).is_err());
    roles_map = roles();
    roles_map.services.insert(INIT.into(), Default::default());
    assert!(contract.check_roles(&roles_map).is_err());
    let mut forged = contract.states()[SERVICE].clone();
    forged.initial = u32::MAX;
    assert!(contract.state_to_portable(&forged, value()).is_err());
}

#[test]
fn artifacts_roundtrip_states_and_keep_old_empty_metadata_bytes() {
    use crate::artifact::{COMPONENT_HEADER, Identity, append_section, encode_orb_roles};
    use sha2::{Digest, Sha256};
    let contract = prepared(WIT);
    let identity = Identity {
        name: "typed".into(),
        api_version: 1,
        world: "orb".into(),
    };
    let empty = encode_orb_roles(&identity, &contract, &ComponentRoles::default());
    let bytes = encode_orb_roles(&identity, &contract, &roles());
    assert!(bytes.starts_with(&empty[..empty.len()]));
    let mut component = COMPONENT_HEADER.to_vec();
    append_section(&mut component, "tembra:orb", &bytes);
    let digest = format!("{:x}", Sha256::digest(&component));
    let restored = PreparedComponent::decode(&component, &[digest]).unwrap();
    assert_eq!(restored.contract.states(), contract.states());
    append_section(&mut component, "tembra:source", b"export default {};");
    assert!(Artifact::decode(&component).is_err());
    let mut legacy = COMPONENT_HEADER.to_vec();
    append_section(&mut legacy, "tembra:orb", &empty);
    let digest = format!("{:x}", Sha256::digest(&legacy));
    assert!(
        PreparedComponent::decode(&legacy, &[digest])
            .unwrap()
            .contract
            .states()
            .is_empty()
    );
}

#[test]
fn independently_copied_state_shapes_and_package_names_share_a_fingerprint() {
    let one = prepared(WIT);
    let local = WIT
        .replace("use state-counter.{counter-state};", "record value { total: u64, debt: s64, title: option<string>, entries: list<u64>, ratio: f64 }")
        .replace("result<counter-state, initial-refusal>", "result<value, initial-refusal>")
        .replace("validate: func(value: counter-state)", "validate: func(value: value)");
    let two = prepared(&local);
    assert_eq!(one.states()[SERVICE].schema, two.states()[SERVICE].schema);
    let renamed = WIT.replace("test:wire", "other:renamed");
    let renamed = Contract::from_source("other.wit", &renamed, Some("orb")).unwrap();
    assert_eq!(
        one.states()[SERVICE].schema,
        renamed
            .function_signature("other:renamed/state-counter-init@1.0.0", "initial", true)
            .unwrap()
    );
}

#[test]
fn wit_state_keeps_the_finite_float_profile() {
    let contract = prepared(WIT);
    let state = &contract.states()[SERVICE];
    for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.0] {
        let mut bad = value();
        bad["ratio"] = Value::from(number);
        assert!(contract.validate_state(state, &bad).is_err());
    }
    assert!(Artifact::package_source("source", 1, &contract, "export default {};").is_err());
}

#[test]
fn verified_components_carry_their_checked_state_roles() {
    let contract = Contract::from_source("state.wit", WIT, Some("orb")).unwrap();
    let mut module = wit_component::dummy_module(
        &contract.resolve,
        contract.world,
        wit_parser::ManglingAndAbi::Standard32,
    );
    wit_component::embed_component_metadata(
        &mut module,
        &contract.resolve,
        contract.world,
        wit_component::StringEncoding::UTF8,
        false,
    )
    .unwrap();
    let component = wit_component::ComponentEncoder::default()
        .module(&module)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap();
    let mut roles = roles();
    roles.states.get_mut(SERVICE).unwrap().version = 2;
    let artifact = contract
        .component_artifact(&component, "typed", 1, &roles)
        .unwrap();
    let restored = Artifact::decode(&artifact).unwrap();
    assert_eq!(restored.contract.states()[SERVICE].version, 2);
    assert_eq!(
        restored.contract.states()[SERVICE].schema,
        prepared(WIT).states()[SERVICE].schema
    );
}

#[test]
fn state_roles_cannot_share_interfaces_or_overlap_reference_views() {
    let source = WIT.replace(
        "world orb {",
        "interface another { call: func(); } world orb { export another;",
    );
    let contract = Contract::from_source("state.wit", &source, Some("orb")).unwrap();
    let mut shared = roles();
    shared.states.insert(
        "test:wire/another@1.0.0".into(),
        shared.states[SERVICE].clone(),
    );
    assert!(contract.check_roles(&shared).is_err());
    let mut reference = roles();
    reference.references.insert(BINDING.into(), SERVICE.into());
    assert!(contract.check_roles(&reference).is_err());
    let mut callback = roles();
    let misplaced = callback.states.remove(SERVICE).unwrap();
    callback.states.insert(INIT.into(), misplaced);
    assert!(contract.check_roles(&callback).is_err());
}

#[test]
fn portable_state_marks_unsafe_integral_floats_even_without_wide_integer_fields() {
    let source = WIT
        .replace("u64", "u32")
        .replace("s64", "s32")
        .replace("owner: u32, revision: u32", "owner: u64, revision: u64");
    let contract = prepared(&source);
    let state = &contract.states()[SERVICE];
    let native = json!({"total":1,"debt":-1,"title":null,"entries":[],"ratio":1e20});
    let portable = contract.state_to_portable(state, native.clone()).unwrap();
    assert_eq!(portable["ratio"]["$tembra"][0], "float");
    assert_eq!(
        contract.state_from_portable(state, &portable).unwrap(),
        native
    );
    let mut javascript = portable.clone();
    javascript["ratio"] = json!({"$tembra":["float","100000000000000000000"]});
    assert_eq!(
        contract.state_from_portable(state, &javascript).unwrap(),
        native
    );
    for spelling in ["NaN", "Infinity", "1e999", " 1e20", "01e20", "1.5", "1"] {
        javascript["ratio"] = json!({"$tembra":["float",spelling]});
        assert!(
            contract.state_from_portable(state, &javascript).is_err(),
            "{spelling}"
        );
    }
    let mut safe = native.clone();
    safe["ratio"] = json!(1.5);
    assert_eq!(
        contract.state_to_portable(state, safe).unwrap()["ratio"],
        json!(1.5)
    );
}

#[path = "state_patch_tests.rs"]
mod patch;

#[test]
fn a_state_that_uses_an_imported_record_has_the_schema_of_its_copy() {
    let copied = WIT.replace(
        "record counter-state { total: u64,",
        "record entry { label: string, amount: s64 } record counter-state { last: option<entry>, total: u64,",
    );
    let used = WIT
        .replace(
            "interface state-counter {",
            "interface catalog { record entry { label: string, amount: s64 } }\ninterface state-counter {\n  use catalog.{entry};",
        )
        .replace(
            "record counter-state { total: u64,",
            "record counter-state { last: option<entry>, total: u64,",
        );
    let with_last = |source: &str| {
        source
            .replace(
                "variant ratio-change { keep, set(f64) }",
                "variant ratio-change { keep, set(f64) } variant last-change { keep, set(option<entry>) }",
            )
            .replace("record patch { ", "record patch { last: last-change, ")
    };
    let copied = prepared(&with_last(&copied));
    let used = prepared(&with_last(&used));
    assert_eq!(
        copied.states()[SERVICE].schema,
        used.states()[SERVICE].schema
    );
    let state = &used.states()[SERVICE];
    let mut native = value();
    native["last"] = Value::Null;
    let mut patch = keep();
    patch["last"] = json!({"tag":"set","val":{"label":"atlas","amount":-3}});
    let next = used.apply_state_patch(state, &native, &patch).unwrap();
    assert_eq!(next["last"], json!({"label":"atlas","amount":-3}));
    patch["last"] = json!({"tag":"set","val":{"label":"atlas"}});
    assert!(used.apply_state_patch(state, &native, &patch).is_err());
}

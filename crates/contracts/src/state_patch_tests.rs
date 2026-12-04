//! Prepared patches validate changed payloads while public application still checks every base.
use super::{SERVICE, WIT, keep, prepared, value};
use crate::StateFieldChange;
use serde_json::{Value, json};

#[test]
fn public_application_refuses_malformed_bases_even_when_the_patch_would_repair_them() {
    let contract = prepared(WIT);
    let state = &contract.states()[SERVICE];
    let mut invalid = value();
    invalid["entries"] = "invalid retained list".into();
    let mut repair = keep();
    repair["entries"] = json!({"tag":"replace","val":[1,2]});
    for patch in [keep(), repair] {
        assert!(contract.apply_state_patch(state, &invalid, &patch).is_err());
    }
    let mut missing = value();
    missing.as_object_mut().unwrap().remove("title");
    let mut repair = keep();
    repair["title"] = json!({"tag":"set","val":null});
    assert!(
        contract
            .apply_state_patch(state, &missing, &repair)
            .is_err()
    );
}

#[test]
fn preparation_exposes_only_checked_changes_and_checks_distinct_indices_without_a_base() {
    let contract = prepared(WIT);
    let state = &contract.states()[SERVICE];
    assert!(
        contract
            .prepare_state_patch(state, &keep())
            .unwrap()
            .changes()
            .is_empty()
    );
    let mut patch = keep();
    patch["title"] = json!({"tag":"set","val":null});
    patch["entries"] = json!({"tag":"update","val":[{"index":u32::MAX,"value":u64::MAX}]});
    let checked = contract.prepare_state_patch(state, &patch).unwrap();
    assert_eq!(checked.changes().len(), 2);
    assert!(
        checked
            .changes()
            .iter()
            .any(|(name, change)| *name == "title"
                && matches!(change, StateFieldChange::Set(Value::Null)))
    );
    let current = value();
    assert!(contract.apply_state_patch(state, &current, &patch).is_err());
    assert_eq!(current, value());
    patch["entries"] = json!({"tag":"update","val":[{"index":1,"value":1},{"index":1,"value":2}]});
    assert!(contract.prepare_state_patch(state, &patch).is_err());
    patch = keep();
    patch["total"] = json!({"tag":"set","val":"18446744073709551615"});
    assert!(contract.prepare_state_patch(state, &patch).is_err());
}

#[test]
fn patch_queries_validate_exact_wire_payloads_without_sending_a_current_value() {
    let contract = prepared(WIT);
    let state = &contract.states()[SERVICE];
    let mut wire = keep();
    wire["total"] = json!({"tag":"set","val":u64::MAX.to_string()});
    wire["debt"] = json!({"tag":"set","val":i64::MIN.to_string()});
    wire["entries"] = json!({"tag":"update","val":[{"index":u32::MAX,"value":"7"}]});
    let request = |patch: &Value| {
        json!({"kind":"state","service":SERVICE,"action":"patch","patch":patch}).to_string()
    };
    let response: Value = serde_json::from_str(&contract.request(&request(&wire))).unwrap();
    assert_eq!(response["ok"], wire);
    let native = contract.state_patch_from_wire(state, wire.clone()).unwrap();
    assert_eq!(native["total"]["val"], json!(u64::MAX));
    assert_eq!(native["debt"]["val"], json!(i64::MIN));
    for malformed in [
        json!({"tag":"update","val":[{"index":0,"value":"1"},{"index":0,"value":"2"}]}),
        json!({"tag":"replace","val":["01"]}),
        json!({"tag":"replace","val":[1]}),
    ] {
        wire["entries"] = malformed;
        let response: Value = serde_json::from_str(&contract.request(&request(&wire))).unwrap();
        assert!(response.get("error").is_some(), "{response}");
    }
}

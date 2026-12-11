//! WIT state keeps the same exact values in methods, observers and RPC snapshots.
use futures::{FutureExt, executor::LocalPool};
use serde_json::{Value, json};
use std::{cell::RefCell, rc::Rc};
use tembra::{
    Host, Reference, WitState,
    rpc::{Options, serve},
};
use tembra_orb_native_fixture::typed::{self, ledger::Book};

const LEDGER: &str = "calculator::example:wit-state/ledger@1.0.0";

fn ledger(pool: &mut LocalPool, host: &Host, key: &str) -> Rc<Reference> {
    let reference = Rc::new(host.get(LEDGER, vec![key.into()], "host").unwrap());
    pool.run_until(reference.ready()).unwrap();
    reference
}

fn call(
    pool: &mut LocalPool,
    host: &Host,
    reference: &Rc<Reference>,
    method: &'static str,
    arguments: Value,
) -> Value {
    let called = reference.clone();
    pool.run_until(host.root("host", move |context| {
        async move {
            called
                .call_portable::<_, Value>(&context, method, arguments)
                .await
        }
        .boxed_local()
    }))
    .unwrap_or_else(|error| panic!("{method}: {error}"))
}

fn entry(serial: u64) -> Value {
    json!({"serial": serial, "labels": ["9007199254740993"]})
}

fn initial() -> Value {
    json!({
        "amount": 9_007_199_254_740_993_u64,
        "debt": -9_007_199_254_740_993_i64,
        "label": "18446744073709551615",
        "items": [entry(1), entry(2), entry(3)],
        "samples": [0, 9_007_199_254_740_993_u64, u64::MAX],
        "bytes": [0, 127, 255],
        "optional": entry(u64::MAX),
        "phase": {"tag": "idle"},
        "ratio": 1.0,
        "mutations": 0,
    })
}

#[test]
fn exact_nested_state_without_serde_survives_sparse_and_structural_updates() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![typed::orb().unwrap()]).unwrap();
    let main = ledger(&mut pool, &host, "main");
    let other = ledger(&mut pool, &host, "other");
    let state = main.state::<Book>().unwrap();
    let observed = Rc::new(RefCell::new(Vec::new()));
    let seen = observed.clone();
    let observation = state
        .subscribe(move |value| {
            seen.borrow_mut().push(value.encode().unwrap());
            Ok(())
        })
        .unwrap();
    assert_eq!(state.value().unwrap().encode().unwrap(), initial());
    assert_eq!(call(&mut pool, &host, &main, "read", json!([])), initial());

    let mut expected = initial();
    expected["amount"] = json!(u64::MAX);
    expected["debt"] = json!(i64::MIN);
    expected["phase"] = json!({"tag": "selected", "val": entry(u64::MAX)});
    expected["mutations"] = json!(1);
    assert_eq!(
        call(&mut pool, &host, &main, "set-bounds", json!([])),
        json!({"tag": "ok", "val": expected})
    );
    expected["items"][1] = entry(u64::MAX);
    expected["mutations"] = json!(2);
    assert_eq!(
        call(&mut pool, &host, &main, "sparse", json!([1, u64::MAX]))["val"],
        expected
    );
    expected["items"]
        .as_array_mut()
        .unwrap()
        .push(entry(9_007_199_254_740_993));
    expected["mutations"] = json!(3);
    assert_eq!(
        call(
            &mut pool,
            &host,
            &main,
            "append",
            json!([9_007_199_254_740_993_u64])
        )["val"],
        expected
    );
    expected["items"].as_array_mut().unwrap().remove(0);
    expected["mutations"] = json!(4);
    assert_eq!(
        call(&mut pool, &host, &main, "remove-first", json!([]))["val"],
        expected
    );
    expected["optional"] = Value::Null;
    expected["mutations"] = json!(5);
    assert_eq!(
        call(&mut pool, &host, &main, "clear-optional", json!([]))["val"],
        expected
    );
    assert_eq!(state.value().unwrap().encode().unwrap(), expected);
    assert_eq!(observed.borrow().last(), Some(&expected));
    assert_eq!(observed.borrow().len(), 6);
    assert_eq!(
        other
            .state::<Book>()
            .unwrap()
            .value()
            .unwrap()
            .encode()
            .unwrap(),
        initial()
    );

    pool.run_until(host.reload(vec![typed::orb().unwrap()], 5_000))
        .unwrap();
    pool.run_until(host.settled());
    assert_eq!(call(&mut pool, &host, &main, "read", json!([])), expected);
    assert_eq!(call(&mut pool, &host, &other, "read", json!([])), initial());
    main.release().unwrap();
    assert!(state.value().is_err());
    observation.detach();
    other.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert!(host.errors().is_empty(), "{:?}", host.errors());
}

#[test]
fn refusals_cancellation_and_stale_candidates_keep_authoritative_state_without_replay() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![typed::orb().unwrap()]).unwrap();
    let main = ledger(&mut pool, &host, "main");
    let state = main.state::<Book>().unwrap();
    assert_eq!(
        call(&mut pool, &host, &main, "refuse", json!([])),
        json!({"tag": "err", "val": "the label was refused"})
    );
    assert_eq!(state.value().unwrap().encode().unwrap(), initial());
    assert_eq!(
        call(&mut pool, &host, &main, "cancel", json!([])),
        json!({"tag": "err", "val": "the call was cancelled"})
    );
    assert_eq!(state.value().unwrap().encode().unwrap(), initial());
    assert_eq!(
        call(&mut pool, &host, &main, "cancel-calls", json!([])),
        json!(0)
    );
    assert_eq!(
        call(&mut pool, &host, &main, "cancel-refused", json!([])),
        json!({"tag": "err", "val": "the call was cancelled"})
    );
    assert_eq!(
        call(&mut pool, &host, &main, "cancel-calls", json!([])),
        json!(1)
    );
    assert_eq!(state.value().unwrap().encode().unwrap(), initial());
    let mut inner = initial();
    inner["amount"] = json!(u64::MAX);
    inner["mutations"] = json!(1);
    assert_eq!(
        call(&mut pool, &host, &main, "nested", json!([])),
        json!({"tag": "ok", "val": [1, inner]})
    );
    assert_eq!(state.value().unwrap().encode().unwrap(), inner);
    assert_eq!(
        call(&mut pool, &host, &main, "nested-refused", json!([])),
        json!({"tag": "err", "val": "the label was refused"})
    );
    inner["mutations"] = json!(2);
    assert_eq!(state.value().unwrap().encode().unwrap(), inner);
    main.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert!(host.errors().is_empty(), "{:?}", host.errors());
}

#[test]
fn stored_floats_normalize_negative_zero_and_refuse_nonfinite_values() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![typed::orb().unwrap()]).unwrap();
    let main = ledger(&mut pool, &host, "main");
    let state = main.state::<Book>().unwrap();
    assert_eq!(
        call(&mut pool, &host, &main, "negative-zero", json!([]))["tag"],
        "ok"
    );
    assert_eq!(state.value().unwrap().ratio.to_bits(), 0.0_f64.to_bits());
    assert_eq!(
        call(&mut pool, &host, &main, "large-finite", json!([]))["val"]["ratio"],
        json!(1e20)
    );
    let retained = state.value().unwrap();
    assert_eq!(
        call(&mut pool, &host, &main, "negative-finite", json!([])),
        json!({"tag": "err", "val": "negative ratio was refused"})
    );
    assert_eq!(
        call(&mut pool, &host, &main, "nonfinite", json!([]))["tag"],
        "err"
    );
    assert!(Rc::ptr_eq(&state.value().unwrap(), &retained));
    main.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn rpc_initial_and_observed_state_encode_only_schema_integer_positions_as_bigints() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![typed::orb().unwrap()]).unwrap();
    let frames = Rc::new(RefCell::new(Vec::<Value>::new()));
    let sent = frames.clone();
    let connection = serve(
        host.clone(),
        Options::new("host".into(), |_, _| true),
        move |bytes| {
            sent.borrow_mut()
                .push(serde_json::from_slice(&bytes).unwrap());
            Ok(())
        },
    );
    connection
        .receive(br#"{"op":"hello","payload":{"version":2,"maxFrame":1048576}}"#)
        .unwrap();
    connection
        .receive(
            &serde_json::to_vec(
                &json!({"id": 1, "op": "get", "payload": {"service": LEDGER, "key": ["main"]}}),
            )
            .unwrap(),
        )
        .unwrap();
    pool.run_until_stalled();
    let acquired = frames
        .borrow()
        .iter()
        .find(|frame| frame["id"] == 1)
        .unwrap()
        .clone();
    let snapshot = &acquired["ok"]["state"];
    assert_eq!(
        snapshot["amount"],
        json!({"$tembra": ["bigint", "9007199254740993"]})
    );
    assert_eq!(
        snapshot["debt"],
        json!({"$tembra": ["bigint", "-9007199254740993"]})
    );
    assert_eq!(
        snapshot["optional"]["serial"],
        json!({"$tembra": ["bigint", u64::MAX.to_string()]})
    );
    assert_eq!(snapshot["label"], "18446744073709551615");
    assert_eq!(snapshot["items"][0]["labels"][0], "9007199254740993");
    assert_eq!(
        snapshot["samples"][2],
        json!({"$tembra": ["bigint", u64::MAX.to_string()]})
    );
    assert_eq!(snapshot["bytes"], json!([0, 127, 255]));
    let main = ledger(&mut pool, &host, "main");
    call(&mut pool, &host, &main, "set-bounds", json!([]));
    let updated = frames
        .borrow()
        .iter()
        .rev()
        .find(|frame| frame["event"] == "state")
        .unwrap()["payload"]["value"]
        .clone();
    assert_eq!(
        updated["amount"],
        json!({"$tembra": ["bigint", u64::MAX.to_string()]})
    );
    assert_eq!(
        updated["debt"],
        json!({"$tembra": ["bigint", i64::MIN.to_string()]})
    );
    call(&mut pool, &host, &main, "clear-optional", json!([]));
    assert_eq!(
        frames
            .borrow()
            .iter()
            .rev()
            .find(|frame| frame["event"] == "state")
            .unwrap()["payload"]["value"]["optional"],
        Value::Null
    );
    main.release().unwrap();
    connection.close();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn reload_refuses_changed_types_names_and_legacy_state_without_reinterpretation() {
    use tembra_orb_native_fixture::schema_state::{changed_name, changed_type, original};
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let baseline = original::orb().unwrap();
    let signature = baseline.declaration().services[0].signature.clone();
    host.install(vec![baseline]).unwrap();
    let reference = Rc::new(
        host.get(
            "calculator::example:state-schema/ledger@1.0.0",
            vec!["main".into()],
            "host",
        )
        .unwrap(),
    );
    pool.run_until(reference.ready()).unwrap();
    assert_eq!(
        call(&mut pool, &host, &reference, "describe", json!([])),
        "42:stable"
    );
    let legacy = tembra::Orb::new("calculator", 2).service(
        tembra::Service::new(
            "calculator::example:state-schema/ledger@1.0.0",
            |declaration| {
                declaration.internal_state(json!({"amount": 42, "label": "stable"}), 1, |_| Ok(()))
            },
        )
        .signature(signature)
        .method("describe", |_state, _context, (): ()| async {
            Ok(String::from("legacy"))
        }),
    );
    for replacement in [
        changed_type::orb().unwrap(),
        changed_name::orb().unwrap(),
        legacy,
    ] {
        let error = pool
            .run_until(host.reload(vec![replacement], 5_000))
            .unwrap_err();
        assert_eq!(error.code, tembra::Code::Conflict, "{error}");
        assert_eq!(error.reason, "state", "{error}");
        assert!(error.message.contains("schema"), "{error}");
        pool.run_until(host.settled());
        assert_eq!(
            call(&mut pool, &host, &reference, "describe", json!([])),
            "42:stable"
        );
        assert_eq!(
            reference
                .state::<original::ledger::Balance>()
                .unwrap()
                .value()
                .unwrap()
                .encode()
                .unwrap(),
            json!({"amount": 42, "label": "stable"})
        );
    }
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

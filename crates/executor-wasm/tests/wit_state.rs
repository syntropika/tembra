//! The same typed mutations run natively and in the real generated component.
#[path = "support/canonical.rs"]
mod canonical;
use canonical::Canonical;
use futures::{FutureExt, executor::LocalPool};
use serde_json::{Value, json};
use std::rc::Rc;
use tembra::{Host, Reference};
use tembra_contracts::ModuleContract;
use tembra_executor_wasm::{Engine, Install, Limits};
use tembra_orb_native_fixture::typed;

fn artifact(bytes: &[u8]) -> Vec<u8> {
    let module = ModuleContract::from_component(bytes, None)
        .unwrap()
        .unwrap();
    let contract = module.contract();
    let roles = contract.embedded_roles(bytes).unwrap();
    contract
        .component_artifact(bytes, "compiled", 1, &roles)
        .unwrap()
}

fn reference(pool: &mut LocalPool, host: &Host, name: &str, key: &str) -> Rc<Reference> {
    let reference = Rc::new(
        host.get(
            &format!("{name}::example:wit-state/ledger@1.0.0"),
            vec![key.into()],
            "host",
        )
        .unwrap(),
    );
    pool.run_until(reference.ready()).unwrap();
    reference
}

fn call_result(
    pool: &mut LocalPool,
    host: &Host,
    reference: &Rc<Reference>,
    method: &'static str,
    arguments: Value,
) -> tembra::Result<Value> {
    let called = reference.clone();
    pool.run_until(host.root("host", move |context| {
        async move {
            called
                .call_portable::<_, Value>(&context, method, arguments)
                .await
        }
        .boxed_local()
    }))
}

fn call(
    pool: &mut LocalPool,
    host: &Host,
    reference: &Rc<Reference>,
    method: &'static str,
    arguments: Value,
) -> Value {
    call_result(pool, host, reference, method, arguments)
        .unwrap_or_else(|error| panic!("{method}: {error}"))
}

#[test]
#[ignore = "requires TEMBRA_WASM_ORB_WIT_STATE"]
fn native_and_compiled_wit_state_keep_exact_values_for_the_same_operations() {
    let path = std::env::var_os("TEMBRA_WASM_ORB_WIT_STATE")
        .expect("TEMBRA_WASM_ORB_WIT_STATE is required");
    let bytes = std::fs::read(path).unwrap();
    let artifact = artifact(&bytes);
    let engine = Engine::new(Limits::default()).unwrap();
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![
        typed::orb().unwrap(),
        engine.load(&artifact, Install::default()).unwrap(),
    ])
    .unwrap();
    let native = reference(&mut pool, &host, "calculator", "main");
    let compiled = reference(&mut pool, &host, "compiled", "main");
    let other = reference(&mut pool, &host, "compiled", "other");
    let native_state = native.state::<Canonical>().unwrap();
    let compiled_state = compiled.state::<Canonical>().unwrap();
    let initial = compiled_state.value().unwrap().0.clone();
    assert_eq!(initial["amount"], json!(9_007_199_254_740_993_u64));
    assert_eq!(initial["label"], "18446744073709551615");
    assert_eq!(native_state.value().unwrap().0, initial);
    let mut other_expected = initial.clone();
    other_expected["items"][0]["serial"] = json!(77);
    other_expected["mutations"] = json!(1);
    assert_eq!(
        call(&mut pool, &host, &other, "sparse", json!([0, 77]))["val"],
        other_expected,
    );
    for reference in [&native, &compiled] {
        assert_eq!(
            call(&mut pool, &host, reference, "update-error", json!([true])),
            json!(["invalid", "state"]),
        );
        assert_eq!(
            call(&mut pool, &host, reference, "update-error", json!([false])),
            json!(["invalid", "state_validation"]),
        );
        assert_eq!(reference.state_snapshot().unwrap().0.revision, 0);
    }
    for (method, arguments) in [
        ("read", json!([])),
        ("set-bounds", json!([])),
        ("sparse", json!([1, u64::MAX])),
        ("sparse-samples", json!([0, u64::MAX])),
        ("append", json!([9_007_199_254_740_993_u64])),
        ("remove-first", json!([])),
        ("clear-optional", json!([])),
        ("refuse", json!([])),
        ("negative-zero", json!([])),
        ("large-finite", json!([])),
        ("negative-finite", json!([])),
        ("nonfinite", json!([])),
        ("nested", json!([])),
        ("nested-refused", json!([])),
        ("cancel-refused", json!([])),
        ("cancel", json!([])),
        ("cancel-calls", json!([])),
    ] {
        let native_answer = call(&mut pool, &host, &native, method, arguments.clone());
        if matches!(method, "cancel" | "cancel-refused") {
            // Prime the cache with another owner before the cancelled call.
            assert_eq!(
                call(&mut pool, &host, &other, "read", json!([])),
                other_expected
            );
        }
        let compiled_answer = call_result(&mut pool, &host, &compiled, method, arguments);
        if matches!(method, "cancel" | "cancel-refused") {
            assert_eq!(
                native_answer,
                json!({"tag":"err", "val":"the call was cancelled"})
            );
            let error = compiled_answer.unwrap_err();
            assert_eq!(
                (error.code, error.reason.as_str()),
                (tembra::Code::Cancelled, "root")
            );
        } else {
            let compiled_answer =
                compiled_answer.unwrap_or_else(|error| panic!("{method}: {error}"));
            assert_eq!(compiled_answer, native_answer, "{method}");
            if method == "cancel-calls" {
                assert_eq!(compiled_answer, json!(0));
            }
        }
        assert_eq!(
            compiled_state.value().unwrap().0,
            native_state.value().unwrap().0,
            "{method}"
        );
        // Alternating objects must not reuse a cache for another owner with the same revision.
        assert_eq!(
            call(&mut pool, &host, &other, "read", json!([])),
            other_expected,
            "{method}: other owner"
        );
        assert_eq!(
            call(&mut pool, &host, &compiled, "read", json!([])),
            compiled_state.value().unwrap().0,
            "{method}: original owner"
        );
    }
    let retained = compiled_state.value().unwrap().0.clone();
    assert_eq!(retained["amount"], json!(u64::MAX));
    assert_eq!(retained["debt"], json!(i64::MIN));
    assert_eq!(retained["optional"], Value::Null);
    assert_eq!(retained["ratio"], json!(1e20));
    pool.run_until(host.reload(
        vec![
            typed::orb().unwrap(),
            engine.load(&artifact, Install::default()).unwrap(),
        ],
        5_000,
    ))
    .unwrap();
    pool.run_until(host.settled());
    assert_eq!(
        call(&mut pool, &host, &compiled, "read", json!([])),
        retained
    );
    assert_eq!(call(&mut pool, &host, &native, "read", json!([])), retained);
    native.release().unwrap();
    compiled.release().unwrap();
    other.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert_eq!(engine.instances(), 0);
    assert!(host.errors().is_empty(), "{:?}", host.errors());
}

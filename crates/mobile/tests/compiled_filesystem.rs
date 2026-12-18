//! Qualify standard WASI capabilities through the same portable mobile component transport.
use futures::executor::block_on;
use serde_json::{Value, json};
use std::sync::Arc;
use tembra_contracts::Contract;
use tembra_mobile::{NativeArtifact, NativeInterpreter, NativePort};

/// Run one exchange; the probe issues no scoped host requests.
fn exchange(port: &Arc<NativePort>, command: Value, declaration: bool) -> Value {
    port.begin(command.to_string(), declaration, None).unwrap();
    let event: Value = serde_json::from_str(&block_on(port.receive()).unwrap()).unwrap();
    assert_eq!(event["event"], "complete", "{event}");
    port.finish().unwrap();
    event["result"].clone()
}

/// Call one probe method, addressed by its export slot (the function id every host sends), and
/// decode its WIT result. `method` is the original WIT name.
fn call(port: &Arc<NativePort>, contract: &Contract, method: &str, path: &str) -> Value {
    let function = contract
        .bind("example:probe/probe@1.0.0", method, true)
        .unwrap();
    let result = exchange(
        port,
        json!({"kind":"invoke","environment":1,"function":function,"args":[path]}),
        false,
    );
    let text = result["ok"]
        .as_str()
        .unwrap_or_else(|| panic!("{method}: {result}"));
    json!({"ok": serde_json::from_str::<Value>(text).unwrap()})
}

#[test]
#[ignore = "requires TEMBRA_WASM_PROBE"]
fn portable_compiled_filesystem_enforces_standard_preopen_permissions() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("input"), "mobile").unwrap();
    let raw = std::fs::read(std::env::var_os("TEMBRA_WASM_PROBE").unwrap()).unwrap();
    let contract = Contract::from_source(
        "probe.wit",
        include_str!("../../executor-wasm/tests/wit/probe/probe.wit"),
        Some("probe-provider"),
    )
    .unwrap();
    let artifact = NativeArtifact::new(
        contract
            .component_artifact(&raw, "probe", 1, &Default::default())
            .unwrap(),
    )
    .unwrap();
    let backend = NativeInterpreter::new(
        json!({"filesystem":{"data":directory.path()}}).to_string(),
        vec![],
    )
    .unwrap();
    assert!(
        backend
            .open(artifact.clone(), "{}".into(), "{}".into(), None)
            .is_err()
    );
    for writable in [false, true] {
        let grants = json!({"system":["clocks"],"filesystem":[{"provider":"data","mount":"/data","writable":writable}]});
        let plan: Value = serde_json::from_str(&artifact.request(json!({"kind":"install","name":"probe","apiVersion":1,"requires":{},"grants":grants,"filesystem":["data"],"network":[]}).to_string())).unwrap();
        let port = backend
            .open(
                artifact.clone(),
                plan["ok"]["bindings"].to_string(),
                grants.to_string(),
                None,
            )
            .unwrap();
        exchange(
            &port,
            json!({"kind":"create","environment":1,"service":"probe"}),
            true,
        );
        assert_eq!(
            call(&port, &contract, "open", "/data/input")["ok"]["tag"],
            "ok"
        );
        assert_eq!(
            call(&port, &contract, "open", "/data/../outside")["ok"]["tag"],
            "err"
        );
        assert_eq!(
            call(&port, &contract, "create-directory", "/data/child")["ok"]["tag"],
            if writable { "ok" } else { "err" }
        );
        if writable {
            assert!(directory.path().join("child").is_dir());
            assert_eq!(
                call(&port, &contract, "remove-directory", "/data/child")["ok"]["tag"],
                "ok"
            );
        }
        port.release(1).unwrap();
        port.shutdown().unwrap();
        assert_eq!(backend.instances(), 0);
    }
    let grants = json!({"system":["clocks"]});
    let plan: Value = serde_json::from_str(
        &artifact.request(
            json!({
                "kind":"install", "name":"probe", "apiVersion":1, "grants":grants,
                "deniedImports":["wasi:filesystem/types@0.3.0", "wasi:filesystem/preopens@0.3.0"],
            })
            .to_string(),
        ),
    )
    .unwrap();
    let port = backend
        .open(
            artifact,
            plan["ok"]["bindings"].to_string(),
            grants.to_string(),
            None,
        )
        .unwrap();
    exchange(
        &port,
        json!({"kind":"create","environment":1,"service":"probe"}),
        true,
    );
    assert_eq!(
        call(&port, &contract, "open", "/data/input")["ok"]["tag"],
        "err"
    );
    port.release(1).unwrap();
    port.shutdown().unwrap();
    assert_eq!(backend.instances(), 0);
}

/// A trap answers `unavailable/wasm_executor`, and the next entry, which the quarantined revision
/// refuses before it begins, completes with `unavailable/wasm_executor_quarantined` and the same
/// message, as a callback's own failure completes.
#[test]
#[ignore = "requires TEMBRA_WASM_PROBE"]
fn portable_refused_entry_after_a_trap_keeps_its_code_and_reason() {
    let raw = std::fs::read(std::env::var_os("TEMBRA_WASM_PROBE").unwrap()).unwrap();
    let contract = Contract::from_source(
        "probe.wit",
        include_str!("../../executor-wasm/tests/wit/probe/probe.wit"),
        Some("probe-provider"),
    )
    .unwrap();
    let artifact = NativeArtifact::new(
        contract
            .component_artifact(&raw, "probe", 1, &Default::default())
            .unwrap(),
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let backend = NativeInterpreter::new(
        json!({"filesystem":{"data":directory.path()}}).to_string(),
        vec![],
    )
    .unwrap();
    let grants = json!({"system":["clocks"],"filesystem":[{"provider":"data","mount":"/data","writable":false}]});
    let plan: Value = serde_json::from_str(&artifact.request(json!({"kind":"install","name":"probe","apiVersion":1,"requires":{},"grants":grants,"filesystem":["data"],"network":[]}).to_string())).unwrap();
    let port = backend
        .open(
            artifact,
            plan["ok"]["bindings"].to_string(),
            grants.to_string(),
            None,
        )
        .unwrap();
    exchange(
        &port,
        json!({"kind":"create","environment":1,"service":"probe"}),
        true,
    );
    let invoke = |method: &str, args: Value| {
        let function = contract
            .bind("example:probe/probe@1.0.0", method, true)
            .unwrap();
        exchange(
            &port,
            json!({"kind":"invoke","environment":1,"function":function,"args":args}),
            false,
        )
    };
    let trapped = invoke("trap", json!([]));
    assert_eq!(trapped["error"]["code"], "unavailable", "{trapped}");
    assert_eq!(trapped["error"]["reason"], "wasm_executor", "{trapped}");
    let message = trapped["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.starts_with("component trap: "), "{message}");
    let refused = invoke("spin", json!([1]));
    assert_eq!(
        refused["error"],
        json!({"code": "unavailable", "reason": "wasm_executor_quarantined", "message": message})
    );
}

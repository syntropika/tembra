//! A compiled Orb reads the kernel's view of its call through `tembra:guest/context`: the call's
//! principal and cancellation, the address of the object it runs on, and the host's log.
//!
//! The fixture is a real component encoded from a small core module, so the test runs without a
//! guest toolchain. Each export forwards one import; the return area an import fills is the one
//! the export returns, because a string, a record of a list and a string, and a tuple of the
//! same two have one canonical layout.
use futures::{FutureExt, executor::LocalPool};
use serde_json::{Value, json};
use std::{
    rc::Rc,
    sync::{Arc, Mutex},
};
use tembra::{Host, Reference};
use tembra_executor_wasm::{Contract, Engine, Install, Limits, LogRecord, PortEvent};

/// The kernel's package, bundled with the contracts; the fixture's world imports its context.
const GUEST: &str = include_str!("../../contracts/wit/tembra/guest.wit");

const WIT: &str = r#"
package example:aware@1.0.0;
interface probe {
  /// The principal of the current call.
  whoami: func() -> string;
  /// Context was unavailable when the instance started.
  outside-on-start: func() -> bool;
  /// The key and the principal of the object running the call.
  whereami: func() -> tuple<list<string>, string>;
  cancelled: func() -> bool;
  /// Cancel the current call, then ask whether it is cancelled.
  abort: func();
  /// Whether the guest observed cancellation before the cancelled call settled.
  observed-cancel: func() -> bool;
  /// Log the message at level info.
  note: func(message: string);
}
world aware { import tembra:guest/context@1.0.0; export probe; }
"#;

const PROBE: &str = "aware::example:aware/probe@1.0.0";

/// Return areas at 16 and 32 lie below the bump allocator's first block at 1024.
const MODULE: &str = r#"(module
  (import "tembra:guest/context@1.0.0" "available" (func $available (result i32)))
  (import "tembra:guest/context@1.0.0" "object" (func $object (param i32)))
  (import "tembra:guest/context@1.0.0" "principal" (func $principal (param i32)))
  (import "tembra:guest/context@1.0.0" "cancelled" (func $cancelled (param i32)))
  (import "tembra:guest/context@1.0.0" "cancel" (func $cancel (param i32)))
  (import "tembra:guest/context@1.0.0" "log" (func $log (param i32 i32 i32 i32)))
  (memory (export "memory") 1)
  (global $outside (mut i32) (i32.const 0))
  (global $observed (mut i32) (i32.const 0))
  (func $start call $available i32.eqz global.set $outside)
  (start $start)
  (global $heap (mut i32) (i32.const 1024))
  ;; A bump allocator: the host lifts strings and lists into fresh aligned blocks; nothing is freed.
  (func (export "cabi_realloc") (param $old i32) (param $old_size i32) (param $align i32) (param $size i32) (result i32)
    (local $block i32)
    global.get $heap
    local.get $align i32.const 1 i32.sub i32.add
    i32.const 0 local.get $align i32.sub i32.and
    local.tee $block
    local.get $size i32.add
    global.set $heap
    local.get $block)
  (func (export "example:aware/probe@1.0.0#whoami") (result i32)
    i32.const 16 call $principal i32.const 20)
  (func (export "example:aware/probe@1.0.0#outside-on-start") (result i32)
    global.get $outside)
  (func (export "example:aware/probe@1.0.0#whereami") (result i32)
    i32.const 32 call $object i32.const 36)
  (func (export "example:aware/probe@1.0.0#cancelled") (result i32)
    i32.const 512 call $cancelled i32.const 513 i32.load8_u)
  (func (export "example:aware/probe@1.0.0#abort")
    i32.const 512 call $cancel i32.const 512 call $cancelled i32.const 513 i32.load8_u global.set $observed)
  (func (export "example:aware/probe@1.0.0#observed-cancel") (result i32)
    global.get $observed)
  ;; Level 2 is `info`, the third case of the enum.
  (func (export "example:aware/probe@1.0.0#note") (param i32 i32)
    i32.const 2 local.get 0 local.get 1 i32.const 512 call $log))"#;

fn artifact() -> Vec<u8> {
    let mut resolve = wit_parser::Resolve::default();
    resolve.push_str("guest.wit", GUEST).unwrap();
    let package = resolve.push_str("aware.wit", WIT).unwrap();
    let world = resolve.select_world(&[package], Some("aware")).unwrap();
    let mut core = wat::parse_str(MODULE).unwrap();
    wit_component::embed_component_metadata(
        &mut core,
        &resolve,
        world,
        wit_component::StringEncoding::UTF8,
        false,
    )
    .unwrap();
    let component = wit_component::ComponentEncoder::default()
        .validate(true)
        .module(&core)
        .unwrap()
        .encode()
        .unwrap();
    Contract::from_source("aware.wit", WIT, Some("aware"))
        .unwrap()
        .component_artifact(&component, "aware", 1, &Default::default())
        .unwrap()
}

/// Call one method under a root of `principal`.
fn call(
    pool: &mut LocalPool,
    host: &Host,
    reference: &Rc<Reference>,
    principal: &str,
    method: &'static str,
    arguments: Value,
) -> tembra::Result<Value> {
    let reference = reference.clone();
    pool.run_until(host.root(principal, move |context| {
        async move {
            reference
                .call::<_, Value>(&context, method, arguments)
                .await
        }
        .boxed_local()
    }))
}

#[test]
fn a_compiled_orb_reads_its_call_and_its_object_and_logs_through_the_kernel() {
    let records: Arc<Mutex<Vec<LogRecord>>> = Arc::default();
    let sink = records.clone();
    let engine = Engine::new(Limits::default())
        .unwrap()
        .on_log(move |record| sink.lock().unwrap().push(record.clone()));
    let aware = engine.load(&artifact(), Install::default()).unwrap();
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![aware]).unwrap();
    let probe = Rc::new(
        host.get(PROBE, vec!["room".into(), "7".into()], "alice")
            .unwrap(),
    );
    pool.run_until(probe.ready()).unwrap();
    assert_eq!(
        call(
            &mut pool,
            &host,
            &probe,
            "alice",
            "outside-on-start",
            json!([])
        )
        .unwrap(),
        true
    );
    // The call's principal is the root's; the object's address is the reference's key and the
    // principal that acquired it.
    assert_eq!(
        call(&mut pool, &host, &probe, "alice", "whoami", json!([])).unwrap(),
        "alice"
    );
    assert_eq!(
        call(&mut pool, &host, &probe, "alice", "whereami", json!([])).unwrap(),
        json!([["room", "7"], "alice"])
    );
    assert_eq!(
        call(&mut pool, &host, &probe, "alice", "cancelled", json!([])).unwrap(),
        false
    );
    // A record carries the host's attribution, never a guest-chosen Orb name.
    assert_eq!(
        call(&mut pool, &host, &probe, "alice", "note", json!(["hello"])).unwrap(),
        Value::Null
    );
    {
        let records = records.lock().unwrap();
        assert_eq!(records.len(), 1, "{records:?}");
        assert_eq!(
            (
                records[0].orb.as_str(),
                records[0].level.as_str(),
                records[0].message.as_str()
            ),
            ("aware", "info", "hello")
        );
    }
    // The guest cancels its own call and observes the cancellation at once.
    let aborted = call(&mut pool, &host, &probe, "alice", "abort", json!([])).unwrap_err();
    assert_eq!(
        (aborted.code, aborted.reason.as_str()),
        (tembra::Code::Cancelled, "root")
    );
    assert_eq!(
        call(
            &mut pool,
            &host,
            &probe,
            "alice",
            "observed-cancel",
            json!([])
        )
        .unwrap(),
        true
    );
    probe.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert!(host.errors().is_empty(), "{:?}", host.errors());
}

/// On a platform port (Node, mobile) a compiled Orb's log never reaches the port as a host
/// request: the session's diagnostics take it, as they take a source Orb's console records. A
/// platform scope refuses `console`, and the refusal would trap the call and retire the Store.
#[test]
fn a_platform_port_never_sees_a_compiled_log_as_a_host_request() {
    let records: Arc<Mutex<Vec<LogRecord>>> = Arc::default();
    let sink = records.clone();
    let engine = Engine::new(Limits::default())
        .unwrap()
        .on_log(move |record| sink.lock().unwrap().push(record.clone()));
    let artifact = tembra_contracts::Artifact::decode(&artifact()).unwrap();
    let bindings = artifact
        .contract
        .providers(&Default::default(), &Default::default())
        .unwrap();
    let port = engine
        .open_port(
            &artifact,
            &bindings,
            &Default::default(),
            &Default::default(),
        )
        .unwrap();
    // The platform kernel declares the Orb root, then one object of the probe service; each
    // tells its address, and the object names its root.
    let declarations = |packet: &str, _| {
        let request: Value = serde_json::from_str(packet).unwrap();
        match request["operation"].as_str() {
            Some("address") => Ok(json!({"key": [], "principal": "host"})),
            Some("orb") => Ok(json!(1)),
            other => panic!("unexpected declaration request {other:?}"),
        }
    };
    port.declare(
        json!({"kind": "create", "environment": 1, "service": null}),
        declarations,
    )
    .unwrap();
    port.declare(
        json!({"kind": "create", "environment": 2, "service": "probe"}),
        declarations,
    )
    .unwrap();
    let note = Contract::from_source("aware.wit", WIT, Some("aware"))
        .unwrap()
        .bind("example:aware/probe@1.0.0", "note", true)
        .unwrap();
    let (_ticket, events) = port
        .begin(
            json!({"kind": "invoke", "environment": 2, "function": note, "args": ["hello"]})
                .to_string(),
        )
        .unwrap();
    loop {
        match events.receive().unwrap() {
            PortEvent::Complete(result) => {
                assert_eq!(result.unwrap(), "null");
                break;
            }
            // The call's principal is read once when the call is admitted; nothing else may
            // reach the port, the log least of all.
            PortEvent::Host { packet, reply, .. } => {
                let request: Value = serde_json::from_str(&packet).unwrap();
                assert_eq!(
                    request["operation"], "context.principal",
                    "the log reached the port as {packet}"
                );
                reply.complete(Ok("\"alice\"".into()));
            }
            PortEvent::Ingress(_) => unreachable!("no incoming HTTP exchange was started"),
        }
    }
    let records = records.lock().unwrap();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        (
            records[0].orb.as_str(),
            records[0].level.as_str(),
            records[0].message.as_str()
        ),
        ("aware", "info", "hello")
    );
}

//! Exercise source packages through the public Rust facade with and without the bundled VM.
#![cfg(all(feature = "wasm", not(target_arch = "wasm32")))]

use tembra::wasm::{Engine, Install, Limits};

const DOUBLER: &[u8] = include_bytes!("fixtures/doubler.orb");

#[test]
fn a_new_engine_requires_explicit_interpreter_configuration() {
    let engine = Engine::new(Limits::default()).unwrap();
    let error = engine
        .load_package(DOUBLER, Install::default())
        .err()
        .expect("a source Orb needs an interpreter");
    assert!(
        error
            .to_string()
            .contains("source Orbs require a configured interpreter"),
        "{error}"
    );
    // A caller-supplied core module must still export the private interpreter ABI.
    let error = engine
        .interpreter(b"\0asm\x01\0\0\0")
        .err()
        .expect("an empty module does not implement the interpreter ABI");
    assert!(error.to_string().contains("interpreter export"), "{error}");
}

#[cfg(feature = "embedded-interpreter")]
#[test]
fn the_embedded_interpreter_installs_and_calls_a_prepared_typescript_orb() {
    use futures::{FutureExt, executor::LocalPool};
    use serde_json::{Value, json};
    use std::rc::Rc;
    use tembra::Host;

    let engine = Engine::new(Limits::default())
        .unwrap()
        .embedded_interpreter()
        .unwrap();
    let error = engine
        .clone()
        .embedded_interpreter()
        .err()
        .expect("the engine already has an interpreter");
    assert!(
        error
            .to_string()
            .contains("interpreter is already configured")
    );

    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![
        engine.load_package(DOUBLER, Install::default()).unwrap(),
    ])
    .unwrap();
    let reference = Rc::new(
        host.get(
            "doubler::example:doubler/arithmetic@1.0.0",
            vec!["main".into()],
            "test",
        )
        .unwrap(),
    );
    pool.run_until(reference.ready()).unwrap();
    let called = reference.clone();
    let result: Value = pool
        .run_until(host.root("test", move |context| {
            async move { called.call(&context, "double", json!([21])).await }.boxed_local()
        }))
        .unwrap();
    assert_eq!(result, json!(42));
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert_eq!(engine.instances(), 0);
}

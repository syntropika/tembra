//! Replace isolated heaps while the existing kernel retains old roots and compatible state.
mod support;
use futures::{FutureExt, channel::oneshot, executor::LocalPool, task::LocalSpawnExt};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{Cursor, Write},
    rc::Rc,
};
use tembra::Host;
use tembra_executor_wasm::{Engine, Install, Limits, OrbPackage};
use zip::{ZipWriter, write::SimpleFileOptions};

/// Make a ZIP from the exact files published by the fixture.
fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for &(name, bytes) in files {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// Build the same distribution envelope the SDK prepares from the TypeScript entry.
fn source_package(bundle: &str) -> Vec<u8> {
    package(&[
        ("orb.json", br#"{"formatVersion":1,"name":"calculator","apiVersion":1,"kind":"source",
            "entry":"orb.ts","bundle":"orb.js","wit":{"entry":"contract.wit","world":"calculator"}}"#),
        ("orb.ts", include_bytes!("../../../packages/ts/sdk/test/fixtures/wasm-orb/orb.ts")),
        ("contract.wit", include_bytes!("../../../packages/ts/sdk/test/fixtures/wasm-orb/contract.wit")),
        ("orb.js", bundle.as_bytes()),
    ])
}

#[test]
fn a_package_exposes_the_wit_tree_used_to_resolve_its_contract() {
    let entry = b"package test:archive;\r\nworld plugin {\r\n  import test:flat/tools;\r\n  import test:nested/types;\r\n  export greeting;\r\n}\r\n";
    let sibling = b"interface greeting { hello: func(); }\n";
    let flat_dependency = b"package test:flat; interface tools {}\n";
    let directory_dependency = b"package test:nested; interface types {}\n";
    let bytes = package(&[
        (
            "orb.json",
            br#"{"formatVersion":1,"name":"archive","apiVersion":1,"kind":"source",
            "entry":"orb.js","wit":{"entry":"contracts/plugin.wit","world":"plugin"}}"#,
        ),
        ("orb.js", b""),
        ("contracts/plugin.wit", entry),
        ("contracts/greeting.wit", sibling),
        ("contracts/deps/flat.wit", flat_dependency),
        ("contracts/deps/nested/types.wit", directory_dependency),
        ("contracts/deps/unrelated.txt", b"excluded"),
        ("contracts/other/invalid.wit", b"excluded"),
        ("contracts-other/invalid.wit", b"excluded"),
        ("invalid.wit", b"excluded"),
    ]);
    let package = OrbPackage::decode(&bytes).unwrap();
    assert_eq!(
        package.wit_files().collect::<BTreeMap<_, _>>(),
        BTreeMap::from([
            ("deps/flat.wit", flat_dependency.as_slice()),
            ("deps/nested/types.wit", directory_dependency.as_slice()),
            ("greeting.wit", sibling.as_slice()),
            ("plugin.wit", entry.as_slice()),
        ]),
    );
    assert_eq!(package.contract().unwrap().world(), "plugin");
}

#[test]
fn a_package_exposes_root_wit_even_when_its_contract_cannot_resolve() {
    let entry = b"package test:archive; world plugin { import test:missing/tools; }";
    let sibling = b"interface greeting { hello: func(); }\n";
    let bytes = package(&[
        (
            "orb.json",
            br#"{"formatVersion":1,"name":"archive","apiVersion":1,"kind":"source",
            "entry":"orb.js","wit":{"entry":"plugin.wit"}}"#,
        ),
        ("orb.js", b""),
        ("plugin.wit", entry),
        ("greeting.wit", sibling),
        ("other/excluded.wit", b"excluded"),
    ]);
    let package = OrbPackage::decode(&bytes).unwrap();
    assert_eq!(
        package.wit_files().collect::<BTreeMap<_, _>>(),
        BTreeMap::from([
            ("greeting.wit", sibling.as_slice()),
            ("plugin.wit", entry.as_slice()),
        ]),
    );
    assert!(matches!(package.contract(), Err(error) if error.to_string().contains("test:missing")));
}

#[test]
fn a_package_without_declared_wit_exposes_no_wit_files() {
    let bytes = package(&[
        (
            "orb.json",
            br#"{"formatVersion":1,"name":"archive","apiVersion":1,"kind":"source","entry":"orb.js"}"#,
        ),
        ("orb.js", b""),
        ("unused.wit", b"excluded"),
    ]);
    let package = OrbPackage::decode(&bytes).unwrap();
    assert!(package.wit_files().next().is_none());
    assert_eq!(package.contract().unwrap().world(), "empty");
}

/// Check declared assets and a raw component package without external fixtures.
#[test]
fn a_component_package_with_assets_installs_without_an_interpreter() {
    let component = wat::parse_str("(component)").unwrap();
    let bytes = package(&[
        (
            "orb.json",
            br#"{"formatVersion":1,"name":"empty","apiVersion":1,"kind":"component",
            "entry":"plugin.wasm","wit":{"entry":"contract.wit"},"assets":["data.txt"]}"#,
        ),
        ("plugin.wasm", &component),
        ("contract.wit", b"package test:archive; world empty {}"),
        ("data.txt", b"asset"),
        ("notes.txt", b"undeclared"),
    ]);
    let wrapped = OrbPackage::decode(&bytes).unwrap();
    assert_eq!(wrapped.asset("data.txt"), Some(b"asset".as_slice()));
    assert_eq!(wrapped.asset("notes.txt"), None);

    let engine = Engine::new(Limits::default()).unwrap();
    let orb = engine.load_package(&bytes, Install::default()).unwrap();
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![orb]).unwrap();
    assert_eq!(engine.instances(), 1);
    pool.run_until(host.close()).unwrap();
    assert_eq!(engine.instances(), 0);
}

/// Install a packaged component directly in the Rust host with no source interpreter configured.
#[test]
#[ignore = "requires TEMBRA_WASM_PROVIDER"]
fn install_a_packaged_rust_component() {
    let component =
        std::fs::read(std::env::var_os("TEMBRA_WASM_PROVIDER").expect("TEMBRA_WASM_PROVIDER"))
            .unwrap();
    let bytes = package(&[
        (
            "orb.json",
            br#"{"formatVersion":1,"name":"arithmetic","apiVersion":1,"kind":"component",
            "entry":"plugin.wasm","wit":{"entry":"contract.wit","world":"arithmetic-provider"}}"#,
        ),
        ("plugin.wasm", &component),
        (
            "contract.wit",
            include_bytes!("../../../examples/wasm-orb/contract.wit"),
        ),
    ]);
    let engine = Engine::new(Limits::default()).unwrap();
    let orb = engine.load_package(&bytes, Install::default()).unwrap();
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![orb]).unwrap();
    let reference = Rc::new(
        host.get(
            "arithmetic::example:integrated/arithmetic@1.0.0",
            vec!["main".into()],
            "alice",
        )
        .unwrap(),
    );
    pool.run_until(reference.ready()).unwrap();
    let called = reference.clone();
    assert_eq!(
        pool.run_until(host.root("alice", move |context| {
            async move {
                called
                    .call::<_, Value>(&context, "double", json!([21]))
                    .await
            }
            .boxed_local()
        }))
        .unwrap(),
        json!(42),
    );
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert_eq!(engine.instances(), 0);
}

/// Run real TypeScript revisions, an aborted opener and per-realm resource cleanup.
#[test]
#[ignore = "requires TEMBRA_WASM_ENGINE and TEMBRA_WASM_ORB_PACKAGE"]
fn replace_and_abort_real_interpreted_orbs() {
    let component =
        std::fs::read(std::env::var_os("TEMBRA_WASM_ENGINE").expect("TEMBRA_WASM_ENGINE")).unwrap();
    let bytes = std::fs::read(
        std::env::var_os("TEMBRA_WASM_ORB_PACKAGE").expect("TEMBRA_WASM_ORB_PACKAGE"),
    )
    .unwrap();
    let package = OrbPackage::decode(&bytes).unwrap();
    let bundle = package.manifest().bundle.as_deref().unwrap();
    let source = std::str::from_utf8(package.file(bundle).unwrap()).unwrap();
    assert_eq!(
        package.asset("assets/label.txt"),
        Some(b"calculator".as_slice())
    );
    assert_eq!(package.asset("notes.txt"), None);
    let engine = Engine::new(Limits::default())
        .unwrap()
        .interpreter(&component)
        .unwrap();
    let install =
        || Install::default().requires("example:integrated/arithmetic@1.0.0", "native.math", 1);
    let prepared = engine.load_package(&bytes, install()).unwrap();
    let native = support::native_math("native.math");
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![native, prepared]).unwrap();
    let reference = Rc::new(
        host.get(
            "calculator::example:integrated/calculation@1.0.0",
            vec!["main".into()],
            "alice",
        )
        .unwrap(),
    );
    pool.run_until(reference.ready()).unwrap();
    let called = reference.clone();
    pool.run_until(host.root("alice", move |context| {
        async move {
            assert_eq!(
                called
                    .call::<_, Value>(&context, "sum", json!([{"values":[1,2,3]}]))
                    .await?,
                12
            );
            Ok(())
        }
        .boxed_local()
    }))
    .unwrap();
    let (started, start) = oneshot::channel();
    let (resume, wait) = oneshot::channel();
    let (finished, finish) = oneshot::channel();
    let old_host = host.clone();
    let old_reference = reference.clone();
    pool.spawner()
        .spawn_local(async move {
            let result = old_host
                .root("alice", move |context| {
                    async move {
                        assert_eq!(
                            old_reference
                                .call::<_, Value>(&context, "recover", json!([]))
                                .await?,
                            42
                        );
                        let _ = started.send(());
                        wait.await.unwrap();
                        old_reference
                            .call::<_, Value>(&context, "recover", json!([]))
                            .await
                    }
                    .boxed_local()
                })
                .await;
            let _ = finished.send(result);
        })
        .unwrap();
    pool.run_until(start).unwrap();
    let changed = source.replace("return 42;", "return 84;");
    assert_ne!(source, changed);
    let replacement = engine
        .load_package(&source_package(&changed), install())
        .unwrap();
    pool.run_until(host.reload(vec![replacement], 5000))
        .unwrap();
    assert_eq!(engine.instances(), 2);
    let called = reference.clone();
    pool.run_until(host.root("alice", move |context| {
        async move {
            assert_eq!(
                called
                    .call::<_, Value>(&context, "recover", json!([]))
                    .await?,
                84
            );
            assert_eq!(
                called.call::<_, Value>(&context, "read", json!([])).await?,
                12
            );
            assert_eq!(
                called
                    .call::<_, Value>(&context, "resource-value", json!([]))
                    .await?,
                42
            );
            Ok(())
        }
        .boxed_local()
    }))
    .unwrap();
    resume.send(()).unwrap();
    assert_eq!(pool.run_until(finish).unwrap().unwrap(), 42);
    pool.run_until(host.settled());
    assert_eq!(engine.instances(), 1);

    let validating = format!(
        r#"{changed}
const originalCreate = globalThis.__tembraOrb.services.calculation.create;
globalThis.__tembraOrb.services.calculation.create = self => originalCreate(new Proxy(self, {{get(target,key) {{
  if (key === "state") return (initial,options) => target.state(initial,{{...options,validate:value => value < 20}});
  if (key === "resource") return (name,options) => target.resource(name,{{...options,async open(signal) {{await tembra.wait(50); return options.open(signal);}}}});
  return Reflect.get(target,key);
}}}}));
"#
    );
    let candidate = engine
        .load_package(&source_package(&validating), install())
        .unwrap();
    let changing_host = host.clone();
    let changing_reference = reference.clone();
    let (changed_state, state_changed) = oneshot::channel();
    pool.spawner()
        .spawn_local(async move {
            futures_timer::Delay::new(std::time::Duration::from_millis(20)).await;
            let result = changing_host
                .root("alice", move |context| {
                    async move {
                        changing_reference
                            .call::<_, Value>(&context, "sum", json!([{"values":[6,6]}]))
                            .await
                    }
                    .boxed_local()
                })
                .await;
            let _ = changed_state.send(result);
        })
        .unwrap();
    assert!(pool.run_until(host.reload(vec![candidate], 5000)).is_err());
    assert_eq!(pool.run_until(state_changed).unwrap().unwrap(), 24);
    assert_eq!(engine.instances(), 1);

    let failing = format!(
        "{changed}\nglobalThis.__tembraOrb.services.calculation.create = (self) => {{ const total=self.state(0); const resource=self.resource('number',{{open(){{throw new Error('opener refused')}}}}); return {{total,resource}}; }};"
    );
    let candidate = engine
        .load_package(&source_package(&failing), install())
        .unwrap();
    assert!(pool.run_until(host.reload(vec![candidate], 5000)).is_err());
    assert_eq!(engine.instances(), 1);
    let called = reference.clone();
    pool.run_until(host.root("alice", move |context| {
        async move {
            assert_eq!(
                called
                    .call::<_, Value>(&context, "recover", json!([]))
                    .await?,
                84
            );
            assert_eq!(
                called.call::<_, Value>(&context, "read", json!([])).await?,
                24
            );
            assert_eq!(
                called
                    .call::<_, Value>(&context, "resource-value", json!([]))
                    .await?,
                42
            );
            Ok(())
        }
        .boxed_local()
    }))
    .unwrap();
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert_eq!(engine.instances(), 0);
}

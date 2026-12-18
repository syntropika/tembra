//! Standard WASI filesystem enforcement through separately configured Orb grants.
use futures::{FutureExt, executor::LocalPool};
use serde_json::{Value, json};
use std::{path::PathBuf, rc::Rc};
use tembra::Host;
use tembra_executor_wasm::{Contract, Engine, FilesystemGrant, Grants, Install, Limits};

// Standard WASI through the raw generated module: read bytes through a stream, write bytes
// through `writeViaStream` with a plain async byte iterable and await its result future.
const SOURCE: &str = r#"const preopens = __tembraStandard['wasi:filesystem/preopens@0.3.0'];
const mount = (path) => { const [[root]] = preopens.getDirectories(); if (!path.startsWith('/data/')) throw new Error('outside the granted mount'); return [root, path.slice(6)]; };
const readText = async (path) => { const [root, relative] = mount(path); const fd = await root.openAt({}, relative, {}, {read: true}); const [stream, done] = fd.readViaStream(0n); let text = ''; for await (const byte of stream) text += String.fromCharCode(byte); await done; return text; };
globalThis.__tembraOrb = {services:{files:{methods:{
    read: async (_e,_c,path) => readText(path),
    write: async (_e,_c,path,content) => {
        const [root, relative] = mount(path);
        const fd = await root.openAt({}, relative, {create: true, truncate: true}, {write: true});
        const bytes = (async function* () { for (let i = 0; i < content.length; i++) yield content.charCodeAt(i) & 0xff; })();
        const result = await fd.writeViaStream(bytes, 0n);
        if (result && result.tag === 'err') throw new Error(`write failed: ${result.val}`);
    },
}}}};"#;

/// Check actual preopens, read-only access and traversal refusal in the same engine binary.
#[test]
#[ignore = "requires TEMBRA_WASM_ENGINE and TEMBRA_WASM_SCRATCH"]
fn wasi_filesystem_grants_are_per_orb() {
    let component =
        std::fs::read(std::env::var_os("TEMBRA_WASM_ENGINE").expect("TEMBRA_WASM_ENGINE")).unwrap();
    let root = PathBuf::from(std::env::var_os("TEMBRA_WASM_SCRATCH").expect("TEMBRA_WASM_SCRATCH"))
        .join(format!("filesystem-{}", std::process::id()));
    std::fs::create_dir_all(root.parent().unwrap()).unwrap();
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("input.txt"), "initial").unwrap();
    let engine = Engine::new(Limits::default())
        .unwrap()
        .interpreter(&component)
        .unwrap()
        .filesystem("data", &root)
        .unwrap();
    let contract = Contract::from_dir(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/wit/storage"),
        Some("storage"),
    )
    .unwrap();
    assert!(
        engine
            .load(
                &contract.source_artifact(SOURCE, "denied", 1).unwrap(),
                Install::default()
            )
            .is_err()
    );
    let writable = Grants {
        filesystem: vec![FilesystemGrant {
            provider: "data".into(),
            mount: "/data".into(),
            writable: true,
        }],
        ..Grants::default()
    };
    let readonly = Grants {
        filesystem: vec![FilesystemGrant {
            provider: "data".into(),
            mount: "/data".into(),
            writable: false,
        }],
        ..Grants::default()
    };
    let writer = engine
        .load(&contract.source_artifact(SOURCE, "writer", 1).unwrap(), {
            let mut install = Install::default();
            install.grants = writable;
            install
        })
        .unwrap();
    let reader = engine
        .load(&contract.source_artifact(SOURCE, "reader", 1).unwrap(), {
            let mut install = Install::default();
            install.grants = readonly;
            install
        })
        .unwrap();
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![writer, reader]).unwrap();
    let writer = Rc::new(
        host.get(
            "writer::example:storage/files@1.0.0",
            vec!["main".into()],
            "alice",
        )
        .unwrap(),
    );
    let reader = Rc::new(
        host.get(
            "reader::example:storage/files@1.0.0",
            vec!["main".into()],
            "alice",
        )
        .unwrap(),
    );
    pool.run_until(writer.ready()).unwrap();
    pool.run_until(reader.ready()).unwrap();
    let references = (writer.clone(), reader.clone());
    pool.run_until(host.root("alice", move |context| {
        async move {
            let (writer, reader) = references;
            assert_eq!(
                writer
                    .call::<_, Value>(&context, "read", json!(["/data/input.txt"]))
                    .await?,
                "initial"
            );
            writer
                .call::<_, Value>(&context, "write", json!(["/data/input.txt", "changed"]))
                .await?;
            assert_eq!(
                reader
                    .call::<_, Value>(&context, "read", json!(["/data/input.txt"]))
                    .await?,
                "changed"
            );
            assert!(
                reader
                    .call::<_, Value>(&context, "write", json!(["/data/input.txt", "forbidden"]))
                    .await
                    .is_err()
            );
            assert!(
                writer
                    .call::<_, Value>(&context, "read", json!(["/data/../outside.txt"]))
                    .await
                    .is_err()
            );
            assert!(
                writer
                    .call::<_, Value>(&context, "read", json!(["/etc/passwd"]))
                    .await
                    .is_err()
            );
            Ok(())
        }
        .boxed_local()
    }))
    .unwrap();
    writer.release().unwrap();
    reader.release().unwrap();
    pool.run_until(host.close()).unwrap();
    assert_eq!(engine.instances(), 0);
    assert_eq!(
        std::fs::read_to_string(root.join("input.txt")).unwrap(),
        "changed"
    );
    std::fs::remove_file(root.join("input.txt")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[cfg(feature = "embedded-interpreter")]
mod permission_replacement {
    use super::*;
    use futures::{
        StreamExt,
        channel::{mpsc, oneshot},
    };
    use std::cell::Cell;
    use tembra::{Orb, Service, core::Code};

    const PREOPENS: &str = "wasi:filesystem/preopens@0.3.0";
    const TYPES: &str = "wasi:filesystem/types@0.3.0";
    const DEP: &str = "example:revoke/dependency@1.0.0";
    const SERVICE: &str = "plugin::example:revoke/plugin@1.0.0";
    const OPTIONAL: &str = "example:revoke/optional@1.0.0";
    const WIT: &str = "package example:revoke@1.0.0;
        interface dependency { park: async func(); bump: func() -> u32; }
        interface optional { read: func() -> string; }
        interface plugin {
            open-file: async func() -> string;
            use-dependency: async func() -> string;
            hold: async func();
            revision: func() -> string;
        }
        world provider { export dependency; }
        world before { import dependency; export plugin; }
        world after { import dependency; import optional; export plugin; }
        world consumer {
            import wasi:filesystem/types@0.3.0;
            import wasi:filesystem/preopens@0.3.0;
            import dependency;
            export plugin;
        }";

    fn artifact(world: &str, revision: &str) -> Vec<u8> {
        let source = format!(
            r#"
            let descriptor;
            globalThis.__tembraOrb = {{
                services: {{plugin: {{
                    create(self) {{ return self.get("{DEP}", "main"); }},
                    methods: {{
                        async openFile() {{
                            const root = __tembraStandard['{PREOPENS}'].getDirectories()[0]?.[0];
                            if (!root) return "no-entry";
                            descriptor = await root.openAt({{}}, "input.txt", {{}}, {{read: true}});
                            return "opened";
                        }},
                        hold(dependency) {{ return dependency.park(); }},
                        async useDependency(dependency) {{
                            try {{ await dependency.park(); return "ready"; }}
                            catch (error) {{ return error.code ? error.code + "/" + error.reason : String(error); }}
                        }},
                        revision() {{ return "{revision}"; }}
                    }}
                }}}}
            }};
        "#
        );
        Contract::from_source("permissions.wit", WIT, Some(world))
            .unwrap()
            .source_artifact(&source, "plugin", 1)
            .unwrap()
    }

    // The test receives a latch only after the guest's provider call starts.
    fn dependency(starts: Rc<Cell<u32>>) -> (Orb, mpsc::UnboundedReceiver<oneshot::Sender<()>>) {
        let (entered, entries) = mpsc::unbounded();
        let signature = Contract::from_source("permissions.wit", WIT, Some("provider"))
            .unwrap()
            .service_signatures()
            .unwrap()
            .remove(DEP);
        let orb = Orb::new("dependency", 1).service(
            Service::new(format!("dependency::{DEP}"), move |_| {
                starts.set(starts.get() + 1);
                Ok(Cell::new(0_u32))
            })
            .signature(signature)
            .method("bump", |count, _, (): ()| async move {
                count.set(count.get() + 1);
                Ok(count.get())
            })
            .method("park", move |_, context, _: Vec<Value>| {
                let (release, parked) = oneshot::channel();
                entered.unbounded_send(release).unwrap();
                async move {
                    futures::future::select(parked, Box::pin(context.signal().cancelled())).await;
                    context.signal().check()
                }
            }),
        );
        (orb, entries)
    }

    fn grant() -> Install {
        Install::default().requires(DEP, "dependency", 1)
    }

    fn call(
        host: &Host,
        reference: &Rc<tembra::Reference>,
        method: &'static str,
    ) -> impl Future<Output = tembra::Result<Value>> + use<> {
        let reference = reference.clone();
        let reply = host
            .spawn_root("alice", move |context| {
                async move {
                    reference
                        .call::<_, Value>(&context, method, json!([]))
                        .await
                }
                .boxed_local()
            })
            .unwrap();
        async move { reply.await.unwrap() }
    }

    /// Reload only the affected Orb while an unrelated root pins the previous version.
    #[test]
    fn granting_and_revoking_permissions_retire_the_store_under_a_pinned_version() {
        let artifact = artifact("consumer", "unchanged");
        let sandbox = tempfile::tempdir().unwrap();
        let file = sandbox.path().join("input.txt");
        std::fs::write(&file, "private").unwrap();
        #[cfg(target_os = "linux")]
        let open = || {
            std::fs::read_dir("/proc/self/fd").unwrap().any(|entry| {
                std::fs::read_link(entry.unwrap().path()).is_ok_and(|path| path == file)
            })
        };
        let engine = Engine::new(Limits::default())
            .unwrap()
            .embedded_interpreter()
            .unwrap()
            .filesystem("data", sandbox.path())
            .unwrap();
        let grants = Grants {
            filesystem: vec![FilesystemGrant {
                provider: "data".into(),
                mount: "/data".into(),
                writable: false,
            }],
            ..Grants::default()
        };
        let denied = || {
            Install::default()
                .deny_import(TYPES)
                .deny_import(PREOPENS)
                .deny_import(DEP)
        };
        for install in [
            denied().deny_import("example:revoke/undeclared@1.0.0"),
            denied().requires(DEP, "dependency", 1),
            {
                let mut install = denied();
                install.grants = grants.clone();
                install
            },
        ] {
            let error = engine.load(&artifact, install).err().unwrap();
            assert_eq!(
                (error.code, error.reason.as_str()),
                (Code::Invalid, "wit_binding")
            );
            assert_eq!(engine.instances(), 0);
        }

        let starts = Rc::new(Cell::new(0));
        let (dependency, mut entries) = dependency(starts.clone());
        let mut pool = LocalPool::new();
        let host = Host::new(pool.spawner());
        host.install(vec![engine.load(&artifact, denied()).unwrap()])
            .unwrap();
        let plugin = Rc::new(host.get(SERVICE, vec!["main".into()], "alice").unwrap());
        pool.run_until(plugin.ready()).unwrap();
        assert_eq!(
            pool.run_until(call(&host, &plugin, "open-file")).unwrap(),
            "no-entry"
        );
        assert_eq!(
            pool.run_until(call(&host, &plugin, "use-dependency"))
                .unwrap(),
            "forbidden/permission_required"
        );

        host.install(vec![dependency]).unwrap();
        let other = Rc::new(
            host.get(&format!("dependency::{DEP}"), vec!["main".into()], "alice")
                .unwrap(),
        );
        pool.run_until(other.ready()).unwrap();
        let other_id = other.object();
        let granted = || {
            let mut install = grant();
            install.grants = grants.clone();
            install
        };
        let filesystem_denied = || grant().deny_import(TYPES).deny_import(PREOPENS);
        pool.run_until(host.reload(
            vec![engine.load(&artifact, filesystem_denied()).unwrap()],
            5_000,
        ))
        .unwrap();
        for (before_file, replacement, after_file, old_open) in [
            ("no-entry", granted(), "opened", false),
            ("opened", denied(), "no-entry", true),
        ] {
            let (resume, pinned) = oneshot::channel();
            let (pin_started, pin_ready) = oneshot::channel();
            let other_in_root = other.clone();
            let plugin_in_root = plugin.clone();
            let pin_finished = host
                .spawn_root("alice", move |context| {
                    async move {
                        assert_eq!(
                            plugin_in_root
                                .call::<_, Value>(&context, "open-file", json!([]))
                                .await?,
                            before_file
                        );
                        let before = other_in_root.call::<_, u32>(&context, "bump", ()).await?;
                        pin_started.send(()).unwrap();
                        pinned.await.unwrap();
                        let refused = plugin_in_root
                            .call::<_, Value>(&context, "open-file", json!([]))
                            .await
                            .unwrap_err();
                        assert_eq!(refused.code, Code::Conflict);
                        assert_eq!(
                            other_in_root.call::<_, u32>(&context, "bump", ()).await?,
                            before + 1
                        );
                        Ok(())
                    }
                    .boxed_local()
                })
                .unwrap();
            let deadline = futures_timer::Delay::new(std::time::Duration::from_secs(10));
            assert!(matches!(
                pool.run_until(futures::future::select(pin_ready, deadline)),
                futures::future::Either::Left((Ok(()), _))
            ));
            #[cfg(target_os = "linux")]
            assert_eq!(open(), old_open);

            let cancelled = Box::pin(call(&host, &plugin, "hold"));
            let entered = pool.run_until(futures::future::select(entries.next(), cancelled));
            let (_latch, cancelled) = match entered {
                futures::future::Either::Left((Some(latch), cancelled)) => (latch, cancelled),
                futures::future::Either::Left((None, _)) => panic!("provider entry signal closed"),
                futures::future::Either::Right((result, _)) => {
                    panic!("guest settled before provider entry: {result:?}")
                }
            };

            let starts_before_revocation = starts.get();
            pool.run_until(
                host.replace_permissions(engine.load(&artifact, replacement).unwrap(), 5_000),
            )
            .unwrap();
            assert_eq!(pool.run_until(cancelled).unwrap_err().code, Code::Cancelled);
            assert_eq!(
                engine.instances(),
                1,
                "the previous Store retired before reload returned"
            );
            #[cfg(target_os = "linux")]
            assert!(!open(), "the previous Store closed its descriptor");
            assert_eq!(
                pool.run_until(call(&host, &plugin, "open-file")).unwrap(),
                after_file
            );
            if old_open {
                assert_eq!(
                    pool.run_until(call(&host, &plugin, "use-dependency"))
                        .unwrap(),
                    "forbidden/permission_required"
                );
            }
            resume.send(()).unwrap();
            pool.run_until(pin_finished).unwrap().unwrap();
            assert_eq!(starts.get(), starts_before_revocation);
            assert_eq!(other.object(), other_id);
        }
        pool.run_until(host.close()).unwrap();
    }

    #[test]
    fn hot_replacement_with_a_new_denied_import_preserves_the_active_revision() {
        let (provider, mut entries) = dependency(Rc::new(Cell::new(0)));
        let engine = Engine::new(Limits::default())
            .unwrap()
            .embedded_interpreter()
            .unwrap();
        let mut pool = LocalPool::new();
        let host = Host::new(pool.spawner());
        host.install(vec![
            provider,
            engine.load(&artifact("before", "old"), grant()).unwrap(),
        ])
        .unwrap();
        let reference = Rc::new(host.get(SERVICE, vec!["main".into()], "alice").unwrap());
        pool.run_until(reference.ready()).unwrap();
        let held = reference.clone();
        let old = host
            .spawn_root("alice", move |context| {
                async move {
                    held.call::<_, Value>(&context, "hold", json!([])).await?;
                    held.call::<_, Value>(&context, "revision", json!([])).await
                }
                .boxed_local()
            })
            .unwrap();
        let resume = pool.run_until(entries.next()).unwrap();
        pool.run_until(host.reload(
            vec![
                    engine
                        .load(&artifact("after", "updated"), grant().deny_import(OPTIONAL))
                        .unwrap(),
                ],
            5_000,
        ))
        .unwrap();
        let updated = pool.run_until(call(&host, &reference, "revision")).unwrap();
        assert_eq!(updated, "updated");
        assert_eq!(engine.instances(), 2);
        resume.send(()).unwrap();
        assert_eq!(pool.run_until(old).unwrap().unwrap(), "old");
        pool.run_until(host.close()).unwrap();
    }
}

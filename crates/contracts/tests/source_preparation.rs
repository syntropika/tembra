#![cfg(feature = "source-preparation")]

use futures::executor::block_on;
use std::{fs, path::Path};
use tembra_contracts::{Artifact, ArtifactImplementation, Contract, Error, SourceIdentity};

const WIT: &str = "
    package example:source@1.0.0;
    interface probe { read: func() -> u32; }
    world app {
        import wasi:random/random@0.3.0;
        import wasi:filesystem/types@0.3.0;
        export probe;
    }
";

/// Return the literal metadata of the fixture without evaluating it.
async fn identity(_: &Contract, _: &Path) -> Result<SourceIdentity, Error> {
    Ok(SourceIdentity {
        name: "host-bundled".into(),
        api_version: 3,
    })
}

#[test]
fn prepares_bytes_through_host_selected_frontend_and_bundler() {
    let root = tempfile::tempdir().unwrap();
    let entry = root.path().join("orb.ts");
    let source = "export default { name: 'host-bundled', apiVersion: 3 } as const;";
    fs::write(&entry, source).unwrap();
    fs::write(root.path().join("other.ts"), "export const offset = 2").unwrap();
    let sdk = root.path().join("node_modules/@syntropika/tembra-sdk");
    fs::create_dir_all(&sdk).unwrap();
    fs::write(
        sdk.join("package.json"),
        r#"{"exports":{".":{"tembra-wasm":"./guest.ts","default":"./host.js"}}}"#,
    )
    .unwrap();
    fs::write(sdk.join("guest.ts"), "export const guest = true").unwrap();
    fs::write(sdk.join("host.js"), "export const host = true").unwrap();
    let contract = Contract::from_source("contract.wit", WIT, Some("app")).unwrap();
    let bytes = block_on(contract.prepare_source(
        &entry,
        async |contract, file: &Path| {
            assert_eq!(fs::read_to_string(file).unwrap(), source);
            assert_eq!(contract.world(), "app");
            assert!(!contract.encode()?.is_empty());
            identity(contract, file).await
        },
        async |request: tembra_contracts::SourceBundleRequest| {
            let entry_id = request.entry();
            let bootstrap = request.load(entry_id)?.unwrap();
            assert!(bootstrap.contains("globalThis.__tembraOrb = orb"));
            let file = request.resolve(entry.to_str().unwrap(), entry_id)?;
            assert_eq!(request.load(&file)?.as_deref(), Some(source));
            let other = request.resolve("./other.js", &file)?;
            assert!(other.ends_with("other.ts"));
            let guest = request.resolve("@syntropika/tembra-sdk", &file)?;
            assert!(guest.ends_with("guest.ts"));
            for name in ["fs", "node:fs", "bun:ffi"] {
                assert!(
                    request
                        .resolve(name, &file)
                        .unwrap_err()
                        .0
                        .contains("host runtime")
                );
            }
            let random = request.resolve("wasi:random/random@0.3.0", &file)?;
            assert!(
                request
                    .load(&random)?
                    .unwrap()
                    .contains("export const getRandomU64")
            );
            assert!(
                request
                    .load("wasi:filesystem/types@0.3.0")?
                    .unwrap()
                    .contains("export const Descriptor")
            );
            assert!(
                request
                    .resolve("wasi:clocks/system-clock@0.3.0", &file)
                    .unwrap_err()
                    .0
                    .contains("does not import")
            );
            Ok("globalThis.__tembraOrb = { name: 'host-bundled', apiVersion: 3 };".into())
        },
    ))
    .unwrap();
    let artifact = Artifact::decode(&bytes).unwrap();
    assert_eq!(artifact.identity.name, "host-bundled");
    assert_eq!(artifact.identity.api_version, 3);
    assert!(matches!(
        artifact.implementation,
        ArtifactImplementation::Source(_)
    ));
}

#[test]
fn rejects_frontend_errors_and_invalid_bundle_output() {
    let contract = Contract::from_source("contract.wit", WIT, Some("app")).unwrap();
    let invalid = block_on(contract.prepare_source(
        "unused.ts",
        async |_: &Contract, _: &Path| Err(Error("semantic check failed".into())),
        async |_| panic!("The bundler ran after a frontend error"),
    ))
    .unwrap_err();
    assert_eq!(invalid.0, "semantic check failed");

    for source in [
        "",
        "import './unbundled.js';",
        "export default {};",
        "import('./unbundled.js');",
        "(require)('./unbundled.js');",
        "const = ;",
    ] {
        let result =
            block_on(contract.prepare_source("unused.ts", identity, async |_| Ok(source.into())));
        assert!(result.is_err(), "accepted {source}");
    }
}

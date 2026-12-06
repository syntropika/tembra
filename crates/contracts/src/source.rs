//! Native preparation for source Orbs with application-selected tooling.
use crate::{
    Contract, Error, Item, Kind, PreparedContract, artifact::Identity, host_serves, javascript_name,
};
use heck::ToUpperCamelCase;
use oxc::span::SourceType;
use oxc_resolver::{ResolveError, ResolveOptions, Resolver};
use std::{
    fs,
    path::{Path, PathBuf},
};

mod syntax;

use self::syntax::{check_module_operations, check_script};

const ENTRY: &str = "tembra:entry";

/// Literal registration metadata produced by the source frontend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceIdentity {
    pub name: String,
    pub api_version: u32,
}

/// A checked source Orb's entry and module hooks for the selected bundler.
#[derive(Debug)]
pub struct SourceBundleRequest {
    entry: PathBuf,
    contract: PreparedContract,
    resolver: Resolver,
}

impl Contract {
    /// Check the authored source with the frontend, then invoke the bundler once and package its
    /// closed script. The frontend receives the resolved WIT contract for bindings and semantic
    /// checking, and must derive the literal registration metadata without executing source.
    ///
    /// The bundler owns its options and uses the request to resolve and load runtime modules.
    pub async fn prepare_source(
        &self,
        entry: impl AsRef<Path>,
        check: impl AsyncFnOnce(&Contract, &Path) -> Result<SourceIdentity, Error>,
        bundle: impl AsyncFnOnce(SourceBundleRequest) -> Result<String, Error>,
    ) -> Result<Vec<u8>, Error> {
        let entry = std::path::absolute(entry).map_err(|error| Error(error.to_string()))?;
        self.check_source_profile()?;
        let registration = check(self, &entry).await?;
        Identity {
            name: registration.name.clone(),
            api_version: registration.api_version,
            world: self.world().to_owned(),
        }
        .validate()?;
        let source = bundle(SourceBundleRequest {
            entry,
            contract: self.prepared().clone(),
            resolver: Resolver::new(ResolveOptions {
                condition_names: ["tembra-wasm", "source", "import", "default"]
                    .map(str::to_owned)
                    .into(),
                extensions: [
                    ".ts", ".tsx", ".mts", ".js", ".jsx", ".mjs", ".cjs", ".json",
                ]
                .map(str::to_owned)
                .into(),
                extension_alias: vec![
                    (
                        ".js".into(),
                        [".ts", ".tsx", ".js"].map(str::to_owned).into(),
                    ),
                    (".mjs".into(), [".mts", ".mjs"].map(str::to_owned).into()),
                ],
                main_fields: ["module", "main"].map(str::to_owned).into(),
                builtin_modules: true,
                node_path: false,
                ..ResolveOptions::default()
            }),
        })
        .await?;
        check_script(&source)?;
        self.source_artifact(&source, &registration.name, registration.api_version)
    }
}

impl SourceBundleRequest {
    /// Return the virtual entry ID that registers the bundled Orb.
    pub fn entry(&self) -> &'static str {
        ENTRY
    }

    /// Select guest package exports, refuse host modules and validate callable WASI imports.
    /// Resolved IDs are absolute file paths or virtual module IDs.
    pub fn resolve(&self, specifier: &str, importer: &str) -> Result<String, Error> {
        if specifier.starts_with("wasi:") {
            self.wasi_interface(specifier)?;
            return Ok(specifier.to_owned());
        }
        let host_runtime = || Error(format!("{importer}: {specifier} requires its host runtime"));
        if specifier.starts_with("node:") || specifier.starts_with("bun:") {
            return Err(host_runtime());
        }
        let importer_path = Path::new(importer);
        let directory = if importer_path.is_absolute() {
            importer_path.parent()
        } else {
            self.entry.parent()
        }
        .ok_or_else(|| Error(format!("Missing directory for {importer}")))?;
        let resolved = self
            .resolver
            .resolve(directory, specifier)
            .map_err(|error| {
                if matches!(error, ResolveError::Builtin { .. }) {
                    host_runtime()
                } else {
                    Error(format!("{importer}: {error}"))
                }
            })?;
        let path = resolved.path();
        if path.extension().is_some_and(|ext| ext == "node") {
            return Err(Error(
                "Native Node packages cannot run inside an Orb".into(),
            ));
        }
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| Error(format!("Module path must be UTF-8: {}", path.display())))
    }

    /// Load the virtual entry, a WASI binding, or checked JavaScript or TypeScript source.
    /// Other file types use the bundler's normal loaders.
    pub fn load(&self, id: &str) -> Result<Option<String>, Error> {
        if id == ENTRY {
            let entry = self
                .entry
                .to_str()
                .ok_or_else(|| Error("Orb entry must be UTF-8".into()))?;
            return Ok(Some(format!(
                "import orb from {}; globalThis.__tembraOrb = orb;",
                serde_json::Value::from(entry)
            )));
        }
        if id.starts_with("wasi:") {
            return self.wasi_module(id).map(Some);
        }
        let Ok(source_type) = SourceType::from_path(id) else {
            return Ok(None);
        };
        let source = fs::read_to_string(id).map_err(|error| Error(format!("{id}: {error}")))?;
        check_module_operations(id, &source, source_type, false)?;
        Ok(Some(source))
    }

    /// Locate the supported interface imported with callable authority.
    fn wasi_interface(&self, specifier: &str) -> Result<&crate::Interface, Error> {
        let interface = self
            .contract
            .model()
            .imports
            .iter()
            .find_map(|entry| match &entry.item {
                Item::Interface(interface)
                    if interface.contract.as_deref() == Some(specifier) && interface.callable() =>
                {
                    Some(interface)
                }
                _ => None,
            })
            .ok_or_else(|| Error(format!("The Orb contract does not import {specifier}")))?;
        if !specifier.ends_with("@0.3.0") || !host_serves(specifier) {
            return Err(Error(format!("{specifier} has no source binding yet")));
        }
        Ok(interface)
    }

    /// Re-export the interpreter's standard functions and resource classes.
    fn wasi_module(&self, specifier: &str) -> Result<String, Error> {
        let interface = self.wasi_interface(specifier)?;
        let mut source = format!(
            "const module = globalThis.__tembraStandard[{}];\nif (!module) throw new Error({});\n",
            serde_json::Value::from(specifier),
            serde_json::Value::from(format!("The Orb contract does not import {specifier}"))
        );
        let functions = interface
            .functions
            .iter()
            .filter(|function| function.kind.freestanding())
            .map(|function| javascript_name(&function.name));
        let resources = interface.resources.values().filter_map(|id| {
            match self.contract.model().types.get(*id as usize)? {
                Kind::Resource(resource) if resource.interface.as_deref() == Some(specifier) => {
                    resource
                        .name
                        .as_deref()
                        .map(ToUpperCamelCase::to_upper_camel_case)
                }
                _ => None,
            }
        });
        for name in functions.chain(resources) {
            use std::fmt::Write as _;
            writeln!(source, "export const {name} = module.{name};").unwrap();
        }
        Ok(source)
    }
}

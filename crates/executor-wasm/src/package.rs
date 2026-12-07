//! Validate the distribution package before preparing it for the existing executor.
mod archive;

use crate::{Engine, Install, failure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Write,
};
use tembra::{Orb, Result};
use tembra_contracts::{Artifact, ArtifactImplementation, Contract};

const MAX_MANIFEST_BYTES: usize = 64 * 1024;

/// An isolated JS/TS Orb or a compiled WebAssembly component.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum OrbPackageKind {
    Source,
    Component,
}

/// The manifest at the root of an Orb package.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct OrbPackageManifest {
    pub format_version: u32,
    pub name: String,
    pub api_version: u32,
    pub kind: OrbPackageKind,
    pub entry: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wit: Option<OrbPackageWit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<String>,
}

/// The WIT package directory, identified by one of its WIT source files.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct OrbPackageWit {
    pub entry: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub world: Option<String>,
}

/// A validated distribution package and its immutable ZIP entries.
pub struct OrbPackage {
    manifest: OrbPackageManifest,
    files: BTreeMap<String, Vec<u8>>,
}

impl OrbPackage {
    /// Maximum compressed input size, including ZIP headers.
    pub const MAX_ARCHIVE_BYTES: usize = archive::MAX_ARCHIVE_BYTES;

    /// Read and validate a .orb ZIP without creating a guest or granting capabilities.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let files = archive::read(bytes)?;
        let data = files
            .get("orb.json")
            .ok_or_else(|| failure("Missing Orb package file: orb.json"))?;
        if data.len() > MAX_MANIFEST_BYTES {
            return Err(failure("Orb package manifest exceeds the size limit"));
        }
        let manifest = serde_json::from_slice(data).map_err(failure)?;
        let package = Self { manifest, files };
        package.check_manifest()?;
        Ok(package)
    }

    /// Return the checked registration and implementation information.
    pub fn manifest(&self) -> &OrbPackageManifest {
        &self.manifest
    }

    /// Read one member for source preparation by a trusted host.
    pub fn file(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(Vec::as_slice)
    }

    /// Read an asset only if the manifest declares it.
    pub fn asset(&self, name: &str) -> Option<&[u8]> {
        self.manifest
            .assets
            .iter()
            .any(|asset| asset == name)
            .then(|| self.file(name))
            .flatten()
    }

    /// Borrow the original `.wit` bytes that [`Self::contract`] stages for resolution.
    /// Paths are relative to the directory of `wit.entry` and include siblings and `deps/`.
    /// The iterator is empty when the manifest omits `wit`.
    pub fn wit_files(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.manifest.wit.iter().flat_map(|wit| {
            let prefix = wit.entry.rfind('/').map_or("", |end| &wit.entry[..=end]);
            self.files.iter().filter_map(move |(file, bytes)| {
                let relative = file.strip_prefix(prefix)?;
                (relative.ends_with(".wit")
                    && (!relative.contains('/') || relative.starts_with("deps/")))
                .then_some((relative, bytes.as_slice()))
            })
        })
    }

    /// Require every named member and check the shape of the selected implementation.
    fn check_manifest(&self) -> Result<()> {
        let manifest = &self.manifest;
        if manifest.format_version != 1 {
            return Err(failure("Unsupported Orb package format version"));
        }
        if manifest.name.trim().is_empty() || manifest.api_version == 0 {
            return Err(failure(
                "Orb package requires a name and a positive u32 API version",
            ));
        }
        let valid_entry = match manifest.kind {
            OrbPackageKind::Source => [".js", ".mjs", ".cjs", ".ts", ".mts", ".cts"]
                .iter()
                .any(|extension| manifest.entry.ends_with(extension)),
            OrbPackageKind::Component => manifest.entry.ends_with(".wasm"),
        };
        if !valid_entry {
            return Err(failure(format!(
                "Invalid Orb package entry: {}",
                manifest.entry
            )));
        }
        self.require(&manifest.entry)?;
        if let Some(wit) = &manifest.wit {
            if !wit.entry.ends_with(".wit")
                || wit
                    .world
                    .as_ref()
                    .is_some_and(|world| world.trim().is_empty())
            {
                return Err(failure("Invalid Orb package WIT entry or world"));
            }
            self.require(&wit.entry)?;
        }
        if let Some(bundle) = &manifest.bundle {
            if manifest.kind != OrbPackageKind::Source
                || !bundle.ends_with(".js")
                || *bundle == manifest.entry
            {
                return Err(failure(
                    "The Orb package bundle must be a separate .js file for a source Orb",
                ));
            }
            self.require(bundle)?;
        }
        let mut assets = BTreeSet::new();
        for asset in &manifest.assets {
            if !assets.insert(asset) {
                return Err(failure("Duplicate Orb package asset"));
            }
            self.require(asset)?;
        }
        Ok(())
    }

    /// Require a file listed by the manifest.
    fn require(&self, name: &str) -> Result<&[u8]> {
        self.file(name)
            .ok_or_else(|| failure(format!("Missing Orb package file: {name}")))
    }

    /// Resolve WIT with the existing parser and its package-local deps directory.
    pub fn contract(&self) -> Result<Contract> {
        let Some(wit) = &self.manifest.wit else {
            return Contract::from_source(
                "empty.wit",
                "package tembra:empty; world empty {}",
                None,
            )
            .map_err(failure);
        };
        let directory = tempfile::tempdir().map_err(failure)?;
        for (relative, bytes) in self.wit_files() {
            let destination = directory.path().join(relative);
            fs::create_dir_all(destination.parent().unwrap()).map_err(failure)?;
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(destination)
                .and_then(|mut file| file.write_all(bytes))
                .map_err(failure)?;
        }
        let result = Contract::from_dir(directory.path(), wit.world.as_deref()).map_err(failure);
        directory.close().map_err(failure)?;
        result
    }

    /// Produce the existing in-memory artifact from a component or a prepared JS bundle.
    pub fn artifact(&self) -> Result<Vec<u8>> {
        let manifest = &self.manifest;
        let entry = self.require(&manifest.entry)?;
        match manifest.kind {
            OrbPackageKind::Source => {
                let bundle = manifest.bundle.as_deref().ok_or_else(|| failure(
                    "A source Orb package needs a prepared JavaScript bundle for native loading",
                ))?;
                let source = std::str::from_utf8(self.require(bundle)?).map_err(failure)?;
                self.contract()?
                    .source_artifact(source, &manifest.name, manifest.api_version)
                    .map_err(failure)
            }
            OrbPackageKind::Component if manifest.wit.is_some() => {
                let contract = self.contract()?;
                let roles = contract.embedded_roles(entry).map_err(failure)?;
                contract
                    .component_artifact(entry, &manifest.name, manifest.api_version, &roles)
                    .map_err(failure)
            }
            OrbPackageKind::Component => {
                let artifact = Artifact::decode(entry).map_err(failure)?;
                if !matches!(
                    artifact.implementation,
                    ArtifactImplementation::Component(_)
                ) || artifact.identity.name != manifest.name
                    || artifact.identity.api_version != manifest.api_version
                {
                    return Err(failure(
                        "Embedded component identity or kind differs from the Orb package manifest",
                    ));
                }
                Ok(entry.to_vec())
            }
        }
    }
}

impl Engine {
    /// Load a .orb package through the same admission and lifecycle as an ordinary artifact.
    pub fn load_package(&self, bytes: &[u8], install: Install) -> Result<Orb> {
        let artifact = OrbPackage::decode(bytes)?.artifact()?;
        self.load(&artifact, install)
    }
}

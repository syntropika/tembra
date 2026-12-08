//! WIT resolution, packaging and real compiled-component verification for native tooling.
//!
//! This module is the only user of `wit-parser` and `wit-component`. Runtime queries are answered
//! by the prepared contract it produces, so tooling and runtimes share one implementation.
use crate::{
    Artifact, Error, PreparedContract,
    artifact::{ComponentRoles, Container, Identity, append_section, encode_orb_roles},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use wit_parser::{
    PackageId, PackageName, Resolve, UnresolvedPackage, UnresolvedPackageGroup, WorldId,
};

/// A resolved package graph with an explicitly selected entry world.
#[derive(Clone)]
pub struct Contract {
    pub(crate) resolve: Resolve,
    pub(crate) world: WorldId,
    prepared: PreparedContract,
    /// The compact index each WIT definition was lowered to, for [`Self::type_names`].
    lowered: std::collections::HashMap<wit_parser::TypeId, u32>,
}

/// A named value type and its spellings in generated client modules.
#[derive(serde::Serialize)]
pub(crate) struct TypeName<'a> {
    pub id: u32,
    pub name: &'a str,
    pub interface: Option<String>,
    pub javascript: String,
    pub qualified: String,
}

/// Every runtime query is answered by the prepared contract.
impl std::ops::Deref for Contract {
    type Target = PreparedContract;

    fn deref(&self) -> &PreparedContract {
        &self.prepared
    }
}

/// Format parser diagnostics with their full context.
fn parser(error: impl std::fmt::Display) -> Error {
    Error(format!("{error:#}"))
}

/// Parse one WIT source into its unresolved package group, rendering errors with context.
pub(crate) fn parse_source(
    path: impl AsRef<Path>,
    source: &str,
) -> Result<UnresolvedPackageGroup, Error> {
    UnresolvedPackageGroup::parse(path, source).map_err(|(map, error)| Error(error.render(&map)))
}

/// Render a resolution error against the Resolve's own (span-adjusted) source map.
fn resolution(resolve: &Resolve, error: wit_parser::ResolveError) -> Error {
    Error(resolve.render_error(&anyhow::Error::from(error)))
}

/// Name the WIT package or dependency path whose parsing failed.
fn package(path: &Path, error: impl std::fmt::Display) -> Error {
    Error(format!(
        "failed to parse WIT package {}: {error:#}",
        path.display()
    ))
}

/// Refuse a parsed package that redefines one already in the Resolve (a bundled standard
/// package or an encoded dependency) with a typed error, before wit-parser's re-add assertion.
fn redefined(
    resolve: &Resolve,
    standard: &BTreeSet<PackageName>,
    origin: &Path,
    group: &UnresolvedPackageGroup,
) -> Result<(), Error> {
    for unresolved in std::iter::once(&group.main).chain(&group.nested) {
        let name = &unresolved.name;
        if resolve.package_names.contains_key(name) {
            let owner = if standard.contains(name) {
                "the standard contracts bundled with Tembra"
            } else {
                "an encoded WIT dependency"
            };
            return Err(Error(format!(
                "WIT package {name} in {} is already provided by {owner}; remove the duplicate",
                origin.display()
            )));
        }
    }
    Ok(())
}

/// What [`Contract::from_dir`] and [`Contract::from_source_in`] read of a directory: the bundled standard packages resolved, with
/// their names and the unresolved packages they were read from, the directory's own packages, and
/// those of its `deps/`.
type ReadDir = (
    Resolve,
    BTreeSet<PackageName>,
    Vec<UnresolvedPackage>,
    UnresolvedPackageGroup,
    Vec<(PathBuf, UnresolvedPackageGroup)>,
);

/// Read a directory of WIT packages and its `deps/` after the bundled standard packages.
fn read_dir(path: &Path) -> Result<ReadDir, Error> {
    let (mut resolve, known) = crate::standard::resolve()?;
    let standard: BTreeSet<_> = resolve.package_names.keys().cloned().collect();
    let main = UnresolvedPackageGroup::parse_dir(path).map_err(|error| package(path, error))?;
    let dependencies = dependencies(&mut resolve, &path.join("deps"))?;
    Ok((resolve, standard, known, main, dependencies))
}

/// The dependency packages of a `deps/` directory, as `Resolve::push_dir` finds them, each with
/// its path: a subdirectory or a text file is parsed, for the checks and the provenance to come;
/// an encoded package (`*.wasm`, `*.wat`, or a `*.wit` whose content is binary) is merged into
/// the Resolve at once and carries no provenance; an exact copy of a bundled standard contract
/// adds nothing. A directory that does not exist holds none.
fn dependencies(
    resolve: &mut Resolve,
    deps: &Path,
) -> Result<Vec<(PathBuf, UnresolvedPackageGroup)>, Error> {
    let mut dependencies = Vec::new();
    if !deps.exists() {
        return Ok(dependencies);
    }
    let mut entries = std::fs::read_dir(deps)
        .and_then(|entries| entries.collect::<std::io::Result<Vec<_>>>())
        .map_err(|error| package(deps, error))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let dependency = entry.path();
        if dependency.is_dir() {
            let group = UnresolvedPackageGroup::parse_dir(&dependency)
                .map_err(|error| package(&dependency, error))?;
            dependencies.push((dependency, group));
            continue;
        }
        let extension = dependency
            .extension()
            .and_then(|extension| extension.to_str());
        if !matches!(extension, Some("wit" | "wasm" | "wat")) {
            continue;
        }
        let bytes = std::fs::read(&dependency).map_err(|error| package(&dependency, error))?;
        if extension == Some("wat") || bytes.starts_with(b"\0asm") {
            // Encoded packages carry no import provenance; worlds that include them
            // conservatively treat every import as explicit.
            resolve
                .push_file(&dependency)
                .map_err(|error| package(&dependency, error))?;
            continue;
        }
        let source = String::from_utf8(bytes).map_err(|error| package(&dependency, error))?;
        // A copy of a bundled standard contract, there so that the directory resolves with
        // `Resolve::push_dir` alone too, adds nothing to the bundled package.
        if crate::bundled(&source) {
            continue;
        }
        let group =
            parse_source(&dependency, &source).map_err(|error| package(&dependency, error))?;
        dependencies.push((dependency, group));
    }
    Ok(dependencies)
}

impl Contract {
    /// Attach explicit typed state roles before deriving service and provider metadata.
    pub fn with_states(
        mut self,
        roles: &std::collections::BTreeMap<String, crate::StateRole>,
    ) -> Result<Self, Error> {
        self.prepared = self.prepared.with_states(roles)?;
        Ok(self)
    }

    /// Prepare the compact runtime contract once for a resolved world. `explicit` lists the
    /// world's own imports; `None` (unknown provenance) treats every import as explicit.
    pub(crate) fn new(
        resolve: Resolve,
        world: WorldId,
        explicit: Option<&BTreeSet<String>>,
    ) -> Result<Self, Error> {
        let (prepared, lowered) = crate::prepare::world(&resolve, world, explicit)?;
        let mut states = std::collections::BTreeMap::new();
        if let Some(docs) = &resolve.worlds[world].docs.contents {
            for line in docs.lines() {
                let Some(role) = line.trim().strip_prefix("@tembra-state ") else {
                    continue;
                };
                let (service, role) = role.split_once(' ').ok_or_else(|| {
                    Error("a @tembra-state declaration needs a service and a JSON role".into())
                })?;
                let role = serde_json::from_str::<crate::StateRole>(role)
                    .map_err(|error| Error(format!("invalid @tembra-state role: {error}")))?;
                if states.insert(service.to_owned(), role).is_some() {
                    return Err(Error(format!("duplicate @tembra-state role for {service}")));
                }
            }
        }
        let prepared = prepared.with_states(&states)?;
        Ok(Self {
            resolve,
            world,
            prepared,
            lowered,
        })
    }

    /// Answer a query of the prepared contract, or `{"kind":"type-names"}`, which only a
    /// contract read from WIT answers with [`Self::type_names`]: the prepared contract, its
    /// describe graph and the artifacts it is packaged into keep no type names.
    pub fn request(&self, packet: &str) -> String {
        #[derive(serde::Deserialize)]
        #[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
        enum Own {
            TypeNames {},
            ClientSignatures {},
        }
        match serde_json::from_str::<Own>(packet) {
            Ok(Own::TypeNames {}) => crate::port::envelope(Ok(self.type_names())),
            Ok(Own::ClientSignatures {}) => {
                crate::port::envelope(self.client_signatures().map_err(|error| {
                    tembra_core::Error::invalid("wit_contract", error.to_string())
                }))
            }
            Err(_) => self.prepared.request(packet),
        }
    }

    /// Validate the host client profile and return the service ABI signatures.
    pub(crate) fn client_signatures(&self) -> Result<BTreeMap<String, String>, Error> {
        self.check_resource_profile()?;
        self.service_signatures()
    }

    /// The WIT name of each record, variant, enum and flags type of the describe graph, by its
    /// `id` there, in id order, with the interface where the name is written, the name's
    /// JavaScript spelling (`Point` for `point`) and that spelling after the name of the
    /// interface that declares the definition (`APoint` for `a`'s `point`), for a client module
    /// where another type has the same name. An alias of one is named too, by its own name: a
    /// type an interface takes with `use b.{point as spot}` is `spot` there, written in that
    /// interface, an alias of `b`'s `point`.
    pub fn type_names(&self) -> serde_json::Value {
        serde_json::json!(self.named_types())
    }

    /// Keep client type names in their prepared type index order.
    pub(crate) fn named_types(&self) -> Vec<TypeName<'_>> {
        use wit_parser::{Type, TypeDefKind, TypeOwner};
        let interface = |owner: TypeOwner| match owner {
            TypeOwner::Interface(owner) => Some(owner),
            TypeOwner::World(_) | TypeOwner::None => None,
        };
        let mut named: Vec<(u32, &wit_parser::TypeDef, &wit_parser::TypeDef)> = self
            .lowered
            .iter()
            .filter_map(|(id, index)| {
                self.resolve.types[*id].name.as_ref()?;
                let mut target = *id;
                while let TypeDefKind::Type(Type::Id(next)) = self.resolve.types[target].kind {
                    target = next;
                }
                let definition = &self.resolve.types[target];
                matches!(
                    definition.kind,
                    TypeDefKind::Record(_)
                        | TypeDefKind::Variant(_)
                        | TypeDefKind::Enum(_)
                        | TypeDefKind::Flags(_)
                )
                .then_some((*index, &self.resolve.types[*id], definition))
            })
            .collect();
        named.sort_unstable_by_key(|(index, ..)| *index);
        named
            .into_iter()
            .map(|(id, written, definition)| {
                let name = written.name.as_deref().unwrap_or_default();
                let declared = interface(definition.owner)
                    .and_then(|owner| self.resolve.interfaces[owner].name.as_deref());
                let qualified = match declared {
                    Some(declared) => format!("{declared}-{name}"),
                    None => name.to_owned(),
                };
                TypeName {
                    id,
                    name,
                    interface: interface(written.owner).and_then(|owner| self.resolve.id_of(owner)),
                    javascript: heck::ToUpperCamelCase::to_upper_camel_case(name),
                    qualified: heck::ToUpperCamelCase::to_upper_camel_case(qualified.as_str()),
                }
            })
            .collect()
    }

    /// Resolve a WIT directory and its local `deps/` without acquiring packages.
    ///
    /// Follows `Resolve::push_dir`: dependency directories and text files are parsed once into
    /// their public unresolved form, so the world's own imports are known before elaboration
    /// adds type-only dependencies. Encoded packages (`*.wasm`, `*.wat`, or a `*.wit` whose
    /// content is binary) are merged through `push_file` and carry no provenance. A `deps/` file
    /// that is a bundled standard contract line for line, as [`Self::standard_dependencies`]
    /// lists them, adds nothing: the bundled package is resolved already. Any other definition
    /// of a bundled package is refused.
    pub fn from_dir(path: impl AsRef<Path>, world: Option<&str>) -> Result<Self, Error> {
        let path = path.as_ref();
        let (resolve, standard, known, main, dependencies) = read_dir(path)?;
        Self::elaborate(resolve, standard, known, (path, main), dependencies, world)
    }

    /// Resolve a world's own WIT source with the packages of a directory, as the bindings of an
    /// Orb module read `path` and `inline` together: the packages the source names and does not
    /// define come from the directory and its `deps/`, read and refused as [`Self::from_dir`] reads
    /// and refuses them: a definition of a bundled standard package, but for a `deps/` file that is
    /// the bundled contract line for line, an encoded package that disagrees with the bundled one
    /// of its name, and a package an encoded dependency defines already. The `#[tembra::orb]`
    /// macro resolves its derived WIT so, once per expansion.
    pub fn from_source_in(
        dir: impl AsRef<Path>,
        name: &str,
        source: &str,
        world: Option<&str>,
    ) -> Result<Self, Error> {
        let dir = dir.as_ref();
        let (resolve, standard, known, consumed, deps) = read_dir(dir)?;
        let main = parse_source(name, source)?;
        let mut dependencies = vec![(dir.to_path_buf(), consumed)];
        dependencies.extend(deps);
        Self::elaborate(
            resolve,
            standard,
            known,
            (Path::new(name), main),
            dependencies,
            world,
        )
    }

    /// Refuse a package the bundled ones or the encoded dependencies define already, add the
    /// parsed packages to the Resolve, dependencies first, and prepare the selected world of the
    /// main package with the provenance of every package read.
    fn elaborate(
        mut resolve: Resolve,
        standard: BTreeSet<PackageName>,
        mut known: Vec<UnresolvedPackage>,
        (origin, main): (&Path, UnresolvedPackageGroup),
        dependencies: Vec<(PathBuf, UnresolvedPackageGroup)>,
        world: Option<&str>,
    ) -> Result<Self, Error> {
        for (origin, group) in dependencies
            .iter()
            .map(|(origin, group)| (origin.as_path(), group))
            .chain([(origin, &main)])
        {
            redefined(&resolve, &standard, origin, group)?;
            known.push(group.main.clone());
            known.extend(group.nested.iter().cloned());
        }
        let dependencies = dependencies.into_iter().map(|(_, group)| group).collect();
        let package = resolve
            .push_groups(main, dependencies)
            .map_err(|error| resolution(&resolve, error))?;
        Self::select(resolve, package, world, &known)
    }

    /// Resolve one self-contained WIT source and require selection for ambiguous worlds.
    pub fn from_source(name: &str, source: &str, world: Option<&str>) -> Result<Self, Error> {
        let (mut resolve, mut known) = crate::standard::resolve()?;
        let standard: BTreeSet<_> = resolve.package_names.keys().cloned().collect();
        let group = parse_source(name, source)?;
        redefined(&resolve, &standard, Path::new(name), &group)?;
        known.push(group.main.clone());
        known.extend(group.nested.iter().cloned());
        let package = resolve
            .push_group(group)
            .map_err(|error| resolution(&resolve, error))?;
        Self::select(resolve, package, world, &known)
    }

    /// Select the entry world, which may be package-qualified and so belong to a dependency,
    /// nested or bundled standard package, and prepare it with that world's own provenance.
    fn select(
        resolve: Resolve,
        package: PackageId,
        world: Option<&str>,
        known: &[UnresolvedPackage],
    ) -> Result<Self, Error> {
        let world = resolve.select_world(&[package], world).map_err(parser)?;
        let explicit = crate::provenance::world(&resolve, world, known);
        Self::new(resolve, world, explicit.as_ref())
    }

    /// Decode an encoded WIT package produced by `encode`.
    ///
    /// A binary WIT package has no import provenance: every interface import is treated as
    /// explicit, so callable imports conservatively require their providers and grants.
    pub fn from_bytes(bytes: &[u8], world: Option<&str>) -> Result<Self, Error> {
        let wit_component::DecodedWasm::WitPackage(resolve, package) =
            wit_component::decode(bytes).map_err(parser)?
        else {
            return Err(Error(
                "prepared contracts require an encoded WIT package".into(),
            ));
        };
        let world = resolve.select_world(&[package], world).map_err(parser)?;
        Self::new(resolve, world, None)
    }

    /// The compact runtime contract embedded in artifacts.
    pub fn prepared(&self) -> &PreparedContract {
        &self.prepared
    }

    /// Check the roles a component declares beyond its contract, as [`Self::component_artifact`]
    /// checks them when `cargo tembra build` packages it: each hook it declares exports a callback
    /// that fits the hook's composition, each hook it contributes to is paired with its import, and
    /// each service policy names an exported service, a host-lifetime one without a linger. The
    /// `#[tembra::orb]` macro asks it of the roles it embeds, so the error comes at `cargo check`.
    pub fn check_roles(&self, roles: &ComponentRoles) -> Result<(), Error> {
        self.prepared.check_roles(roles)
    }

    /// Encode the resolved package and standard dependencies for in-memory binding generation.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let package = self.resolve.worlds[self.world]
            .package
            .ok_or_else(|| Error("selected world has no package".into()))?;
        wit_component::encode(&self.resolve, package, false).map_err(parser)
    }

    /// The bundled standard contracts this contract depends on, directly or through another of
    /// its packages, as `(file name, source)` in dependency order. A directory holding the
    /// contract's own packages, with these files in its `deps/`, resolves on its own: with
    /// `Resolve::push_dir`, as another Orb's bindings read it, and with [`Self::from_dir`].
    pub fn standard_dependencies(&self) -> Vec<(&'static str, &'static str)> {
        let standard = crate::standard::packages();
        let roots = self.resolve.packages.iter().filter_map(|(id, package)| {
            (!standard.iter().any(|(name, ..)| *name == package.name)).then_some(id)
        });
        self.standard_dependencies_from(roots)
    }

    /// Collect bundled dependencies of the packages included in one output.
    pub(crate) fn standard_dependencies_from(
        &self,
        roots: impl IntoIterator<Item = PackageId>,
    ) -> Vec<(&'static str, &'static str)> {
        let standard = crate::standard::packages();
        // Every package a package of the contract reaches, a bundled one included: a bundled
        // package resolves only with the bundled packages it builds on.
        let mut reached = BTreeSet::new();
        let mut pending: Vec<PackageId> = roots.into_iter().collect();
        while let Some(id) = pending.pop() {
            for dependency in self.resolve.package_direct_deps(id) {
                if reached.insert(dependency) {
                    pending.push(dependency);
                }
            }
        }
        standard
            .into_iter()
            .filter(|(name, ..)| {
                self.resolve
                    .package_names
                    .get(name)
                    .is_some_and(|id| reached.contains(id))
            })
            .map(|(_, file, source)| (file, source))
            .collect()
    }

    /// Require a compiled component's exported interfaces and signatures to match this world.
    pub fn check_component_exports(&self, bytes: &[u8]) -> Result<(), Error> {
        verify_component(&self.prepared, bytes)
    }

    /// Compare complete exported signatures independently of resolver-local type indexes.
    pub fn check_exports(&self, other: &Self) -> Result<(), Error> {
        if self.signatures(true)? != other.signatures(true)? {
            return Err(Error(
                "component export signatures differ from the selected WIT world".into(),
            ));
        }
        Ok(())
    }

    /// Package a closed source bundle for the selected world.
    pub fn source_artifact(
        &self,
        source: &str,
        name: &str,
        api_version: u32,
    ) -> Result<Vec<u8>, Error> {
        Artifact::package_source(name, api_version, &self.prepared, source)
    }

    /// Package a component with typed roles; WIT owns every callback and view signature.
    ///
    /// Contribution roles name exported hook callbacks. Reference roles map an imported
    /// reference-view binding to the provider interface it addresses. Hook roles name the hooks
    /// the component declares, and service roles the lifetime of its services, which it cannot
    /// state in WIT. Each is checked here and again whenever the artifact is decoded.
    pub fn component_artifact(
        &self,
        component: &[u8],
        name: &str,
        api_version: u32,
        roles: &ComponentRoles,
    ) -> Result<Vec<u8>, Error> {
        self.prepared.check_resource_profile()?;
        self.prepared.check_roles(roles)?;
        self.prepared.reference_bindings(&roles.references)?;
        self.prepared.state_bindings(&roles.states)?;
        let identity = Identity {
            name: name.into(),
            api_version,
            world: self.prepared.world().to_owned(),
        };
        identity.validate()?;
        if !Container::parse(component)?.tembra.is_empty() {
            return Err(Error(
                "component already contains Orb artifact metadata".into(),
            ));
        }
        self.check_component_exports(component)?;
        let mut bytes = component.to_vec();
        append_section(
            &mut bytes,
            "tembra:orb",
            &encode_orb_roles(&identity, &self.prepared, roles),
        );
        Ok(bytes)
    }

    /// The roles a component built with `#[orb]` carries in its
    /// [`EmbeddedManifest`](crate::EmbeddedManifest), checked against this world: the hooks it
    /// declares, with their composition, the hooks it contributes to, with their priorities, the
    /// lifetimes and lingers of its services, and the reference views of the interfaces it
    /// imports by key, each mapped to the provider interface it reaches. A component without a
    /// manifest carries none.
    ///
    /// Every tool packaging such a component passes these roles to [`Self::component_artifact`],
    /// so the artifact keeps what the module declared whichever tool packaged it.
    pub fn embedded_roles(&self, component: &[u8]) -> Result<ComponentRoles, Error> {
        crate::embedded::roles(&self.prepared, component)
    }
}

/// Require exact exports and check every retained executable import against its declared signature.
pub(crate) fn verify_component(expected: &PreparedContract, bytes: &[u8]) -> Result<(), Error> {
    let wit_component::DecodedWasm::Component(resolve, world) =
        wit_component::decode(bytes).map_err(parser)?
    else {
        return Err(Error("expected an executable WebAssembly component".into()));
    };
    // A decoded component has no import provenance; only signatures are compared here.
    let (actual, _) = crate::prepare::world(&resolve, world, None)?;
    if expected.signatures(true)? != actual.signatures(true)? {
        return Err(Error(
            "component export signatures differ from the selected WIT world".into(),
        ));
    }
    if expected.used_import_signatures(&actual)? != actual.signatures(false)? {
        return Err(Error(
            "component import signatures differ from the selected WIT world".into(),
        ));
    }
    Ok(())
}

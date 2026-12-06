//! Prepared WIT contracts and explicit provider selection for Orb registration.
//!
//! Runtimes use [`PreparedContract`], a compact typed model decoded and re-validated from each
//! artifact without a WIT parser. The default `authoring` feature adds [`Contract`], which
//! resolves WIT, packages artifacts and verifies real compiled components.
mod artifact;
#[cfg(feature = "authoring")]
mod authoring;
mod codec;
mod describe;
mod embedded;
pub mod guest;
mod hooks;
mod implementation;
mod lower;
mod model;
#[cfg(feature = "authoring")]
mod module_contract;
mod permissions;
mod port;
#[cfg(feature = "authoring")]
mod prepare;
#[cfg(feature = "authoring")]
mod provenance;
mod references;
mod resource_profile;
mod roles;
mod selection;
mod signatures;
#[cfg(feature = "source-preparation")]
mod source;
#[cfg(feature = "authoring")]
mod standard;
mod standard_sources;
mod state_patch;
mod state_shape;
mod state_value;
mod states;
#[cfg(feature = "authoring")]
mod typescript;
mod validate;

pub use artifact::{
    Artifact, ComponentRoles, Identity, Implementation as ArtifactImplementation, PreparedComponent,
};
#[cfg(feature = "authoring")]
pub use authoring::Contract;
pub use embedded::EmbeddedManifest;
pub use hooks::{ContributionBinding, HookBinding, HookComposition, HookPlan};
pub use implementation::{
    Implementation, IngressBinding, Lifetime, ServiceBinding, ServiceImplementation,
};
pub use lower::{Binding, HostImport, Plan};
pub use model::{
    Case, Entry, Field, Function, FunctionKind, Interface, Item, Kind, Model, PreparedContract,
    ResourceIdentity, Ty,
};
#[cfg(feature = "authoring")]
pub use module_contract::{ModuleContract, WrittenContract};
pub use permissions::{
    FilesystemGrant, Grants, HttpGrant, NetworkGrant, SystemCapability, host_serves,
    system_capability,
};
pub use port::envelope;
#[cfg(feature = "authoring")]
pub use prepare::check_value_type;
pub use references::ReferenceBinding;
pub use resource_profile::{ResourceSignature, SignaturePart, SignatureReason, SignatureRefusal};
pub use roles::ServicePolicy;
pub use selection::OrbProvider;
#[cfg(feature = "source-preparation")]
pub use source::{SourceBundleRequest, SourceIdentity};
#[doc(hidden)]
pub use standard_sources::{WASI_SOURCES, bundled};
pub use state_patch::{CheckedStatePatch, StateFieldChange};
pub use states::{StateBinding, StateRole};
/// The kernel's rules on what an Orb declares, which it checks when it installs one: re-exported
/// for the `#[tembra::orb]` macro, which checks them at `cargo check`.
#[cfg(feature = "authoring")]
pub use tembra_core::{
    RESERVED_MEMBERS, admits_linger, admits_principal, reserved_member, valid_version,
};
pub use validate::javascript_name;

/// A diagnostic produced before an Orb enters the kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    /// Display the contract diagnostic without discarding parser context.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// Qualify a service by its provider and complete, versioned interface identity.
pub fn service_name(provider: &str, contract: &str) -> String {
    format!("{provider}::{contract}")
}

/// The one standard export served through the host-local incoming HTTP adapter.
///
/// It is recognized by this exact identity only. Its owned `request`/`response` resources never
/// become portable Orb values: the export lowers to no kernel service metadata, no signature and
/// no value-profile slot, and the host's ingress adapter is its only caller.
pub const HTTP_HANDLER: &str = "wasi:http/handler@0.3.0";

#[cfg(all(test, feature = "authoring"))]
mod artifact_tests;
#[cfg(all(test, feature = "authoring"))]
mod conformance_tests;
#[cfg(all(test, feature = "authoring"))]
mod ingress_tests;
#[cfg(all(test, feature = "authoring"))]
mod module_contract_tests;
#[cfg(test)]
mod permission_tests;
#[cfg(test)]
mod prepared_tests;
#[cfg(all(test, feature = "authoring"))]
mod provenance_tests;
#[cfg(all(test, feature = "authoring"))]
mod reference_tests;
#[cfg(all(test, feature = "authoring"))]
mod resource_identity_tests;
#[cfg(all(test, feature = "authoring"))]
mod resource_profile_tests;
#[cfg(all(test, feature = "authoring"))]
mod tests;
#[cfg(all(test, feature = "authoring"))]
mod wire_tests;

#[cfg(all(test, feature = "authoring"))]
mod state_tests;

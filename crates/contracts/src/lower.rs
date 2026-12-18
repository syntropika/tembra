//! Explicit provider bindings and lowering into the existing kernel metadata model.
use crate::{
    Error, HTTP_HANDLER, guest,
    model::{Entry, FunctionKind, Interface, Item, PreparedContract},
    service_name,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use tembra_core::{Orb, Requirement, Service};

/// An installation chooses a provider; a WIT import alone never grants authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Binding {
    Orb {
        name: String,
        api_version: u32,
    },
    Host {
        provider: String,
    },
    /// The kernel serves this import itself (`tembra:guest`): no provider and no grant.
    Kernel,
    /// The import of a hook this Orb declares and also exports: calling it runs the hook's plan
    /// through the kernel. No provider, no grant, no requirement.
    Hook,
    /// The host explicitly denies this declared import. It names no provider.
    Denied,
}

/// A host capability to resolve against separately configured providers and grants.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostImport {
    pub binding: String,
    pub contract: String,
    pub provider: String,
}

/// Prepared metadata retains host imports separately from executable Orb requirements.
#[derive(Debug)]
pub struct Plan {
    pub orb: Orb,
    pub host_imports: Vec<HostImport>,
    /// Exact WASI interfaces served with empty grants.
    pub denied_wasi: BTreeSet<String>,
    /// The incoming HTTP export ([`HTTP_HANDLER`]) this Orb serves through the host-local
    /// ingress adapter. It is deliberately absent from `orb.services`: it has no portable
    /// entrypoint and no Orb can bind to it.
    pub ingress: Option<String>,
}

/// Host provider bound to `wasi:http/types` for an Orb that only serves incoming HTTP.
///
/// The types interface carries no outgoing authority by itself; `wasi:http/client` still needs an
/// HTTP grant. [`PreparedContract::plan`] admits this provider only for `wasi:http/types` of a
/// contract that exports [`HTTP_HANDLER`].
pub const INGRESS_PROVIDER: &str = HTTP_HANDLER;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PlanDescription<'a> {
    orb: OrbDescription<'a>,
    host_imports: &'a [HostImport],
    #[serde(skip_serializing_if = "Option::is_none")]
    ingress: Option<&'a str>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OrbDescription<'a> {
    name: &'a str,
    api_version: u32,
    services: Vec<ServiceDescription<'a>>,
    requires: Vec<RequirementDescription<'a>>,
    hooks: &'a std::collections::BTreeSet<String>,
    hook_signatures: &'a BTreeMap<String, String>,
}
#[derive(Serialize)]
struct ServiceDescription<'a> {
    name: &'a str,
    methods: &'a std::collections::BTreeSet<String>,
    lifetime: &'static str,
    linger: u32,
    signature: &'a Option<String>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RequirementDescription<'a> {
    orb: &'a str,
    api_version: u32,
    services: &'a BTreeMap<String, std::collections::BTreeSet<String>>,
    signatures: &'a BTreeMap<String, String>,
    hooks: &'a std::collections::BTreeSet<String>,
    hook_signatures: &'a BTreeMap<String, String>,
}

impl Plan {
    /// Serialize typed metadata without retaining executable callback values.
    pub fn describe(&self) -> serde_json::Value {
        serde_json::to_value(PlanDescription {
            host_imports: &self.host_imports,
            ingress: self.ingress.as_deref(),
            orb: OrbDescription {
                name: &self.orb.name,
                api_version: self.orb.api_version,
                hooks: &self.orb.hooks,
                hook_signatures: &self.orb.hook_signatures,
                services: self
                    .orb
                    .services
                    .iter()
                    .map(|service| ServiceDescription {
                        name: &service.name,
                        methods: &service.methods,
                        lifetime: service.lifetime.as_str(),
                        linger: service.linger_ms,
                        signature: &service.signature,
                    })
                    .collect(),
                requires: self
                    .orb
                    .requires
                    .iter()
                    .map(|requirement| RequirementDescription {
                        orb: &requirement.orb,
                        api_version: requirement.api_version,
                        services: &requirement.methods,
                        signatures: &requirement.signatures,
                        hooks: &requirement.hooks,
                        hook_signatures: &requirement.hook_signatures,
                    })
                    .collect(),
            },
        })
        .expect("serializable Orb plan")
    }
}

/// Whether an export entry is the exact standard incoming HTTP handler.
///
/// Recognition is by the exact versioned identity, bound under its own key, with the standard
/// shape `handle: async func(request) -> result<response, error-code>`. The compiled worker
/// additionally checks the binary's actual function type against the host resource types.
pub(crate) fn is_ingress(entry: &Entry) -> bool {
    let Item::Interface(interface) = &entry.item else {
        return false;
    };
    entry.key == HTTP_HANDLER
        && interface.contract.as_deref() == Some(HTTP_HANDLER)
        && matches!(
            interface.functions.as_slice(),
            [function] if function.name == "handle"
                && function.kind == FunctionKind::AsyncFreestanding
                && function.params.len() == 1
                && function.result.is_some()
        )
}

impl PreparedContract {
    /// The exact incoming HTTP export, if this world serves one.
    pub fn ingress(&self) -> Option<&str> {
        self.model()
            .exports
            .iter()
            .any(is_ingress)
            .then_some(HTTP_HANDLER)
    }

    /// The exported interfaces that become services, each with its identity, in world order:
    /// named interfaces with functions, exported under their own identity. The kernel callbacks
    /// are answered to the kernel and the incoming HTTP handler is served only through the
    /// host-local ingress adapter; neither becomes portable service metadata.
    fn service_interfaces(&self) -> Result<Vec<(String, &Interface)>, Error> {
        let mut interfaces = Vec::new();
        let mut aliases = BTreeMap::new();
        for entry in &self.model().exports {
            if is_ingress(entry)
                || matches!(&entry.item, Item::Interface(interface)
                if interface.contract.as_deref().is_some_and(|identity| self.state_callback(identity)))
            {
                continue;
            }
            let Entry { key, item } = entry;
            match item {
                Item::Interface(interface) => {
                    let contract = interface.contract.clone().ok_or_else(|| {
                        Error("anonymous export needs an explicit service mapping".into())
                    })?;
                    // Kernel callbacks are answered to the kernel, never offered as services.
                    if guest::reserved(&contract) {
                        if guest::PAIRS.iter().any(|(_, export)| contract == *export) {
                            continue;
                        }
                        return Err(Error(format!(
                            "{contract}: the tembra namespace is reserved for kernel interfaces"
                        )));
                    }
                    let alias =
                        crate::javascript_name(interface.name.as_deref().unwrap_or_default());
                    if let Some(previous) = aliases.insert(alias.clone(), contract.clone()) {
                        return Err(Error(format!(
                            "ambiguous JavaScript service {alias}: {previous} and {contract}"
                        )));
                    }
                    let mut methods = BTreeMap::new();
                    for function in &interface.functions {
                        let method = &function.name;
                        let spelling = crate::javascript_name(method);
                        if let Some(previous) = methods.insert(spelling.clone(), method) {
                            return Err(Error(format!(
                                "{contract}: ambiguous JavaScript method {spelling}: {previous} and {method}"
                            )));
                        }
                    }
                    if *key != contract {
                        return Err(Error(
                            "export aliases require an explicit service mapping".into(),
                        ));
                    }
                    if !interface.functions.is_empty() {
                        interfaces.push((contract, interface));
                    }
                }
                Item::Type(_) => {}
                Item::Function(_) => {
                    return Err(Error(
                        "world function exports need an explicit service mapping".into(),
                    ));
                }
            }
        }
        Ok(interfaces)
    }

    /// Lower named exported interfaces; executors check their supported transport separately.
    pub(crate) fn services(&self, provider: &str) -> Result<Vec<Service>, Error> {
        self.service_interfaces()?
            .into_iter()
            .map(|(contract, interface)| {
                let mut service = Service::new(
                    service_name(provider, &contract),
                    interface
                        .functions
                        .iter()
                        .map(|function| function.name.clone()),
                );
                service.signature = Some(self.digest(interface)?);
                Ok(service)
            })
            .collect()
    }

    /// The signature of each exported interface that becomes a service, by the interface's
    /// identity: the digest [`Self::plan`] gives the service named `service_name(orb, identity)`.
    /// A native provider of the interface declares it on its `Service`, and the kernel admits it
    /// against the same contract.
    pub fn service_signatures(&self) -> Result<BTreeMap<String, String>, Error> {
        self.service_interfaces()?
            .into_iter()
            .map(|(contract, interface)| Ok((contract, self.digest(interface)?)))
            .collect()
    }

    /// What an Orb provider of the import `binding` offers, as [`Self::plan`] requires it of the
    /// provider an installation selects: the identity of the interface the provider exports, the
    /// signature of that interface and the names of its functions. A reference view, which
    /// `reference` maps to the provider interface it addresses, requires that interface, with the
    /// signature and the methods derived from the view's resource. A native consumer of the import
    /// requires the same of its provider, so the kernel admits both against one contract.
    pub fn import_requirement(
        &self,
        binding: &str,
        reference: Option<&str>,
    ) -> Result<(String, String, std::collections::BTreeSet<String>), Error> {
        if let Some(target) = reference {
            let view = self.reference_binding(binding, target)?;
            return Ok((
                view.interface,
                view.signature,
                view.methods.into_values().collect(),
            ));
        }
        let (_, interface) = self
            .provided_imports()?
            .into_iter()
            .find(|(key, _)| *key == binding)
            .ok_or_else(|| Error(format!("{binding} is no import of the world")))?;
        let contract = interface
            .contract
            .clone()
            .ok_or_else(|| Error("anonymous import needs an explicit provider mapping".into()))?;
        Ok((
            contract,
            self.digest(interface)?,
            interface
                .functions
                .iter()
                .map(|function| function.name.clone())
                .collect(),
        ))
    }

    /// Admit denials for callable interfaces with a supported denial path.
    pub(crate) fn check_denied_import(
        &self,
        binding: &str,
        interface: &Interface,
    ) -> Result<(), Error> {
        if interface.contract.as_deref().is_some_and(|contract| {
            contract.starts_with("wasi:") && !crate::permissions::deniable_wasi(contract)
        }) {
            return Err(Error(format!(
                "{binding}: only wasi:filesystem imports support explicit WASI denials"
            )));
        }
        if let Some(contract) = interface.contract.as_deref()
            && interface.callable()
            && !guest::reserved(contract)
            && self.state_for_binding(binding).is_none()
            && if contract.starts_with("wasi:") {
                binding == contract && crate::permissions::deniable_wasi(contract)
            } else {
                interface.explicit
            }
        {
            return Ok(());
        }
        Err(Error(format!("{binding}: unsupported denied import")))
    }

    /// Derive kernel metadata after selecting installed Orb and host providers explicitly.
    pub fn plan(
        &self,
        name: &str,
        api_version: u32,
        bindings: &BTreeMap<String, Binding>,
    ) -> Result<Plan, Error> {
        if name.trim().is_empty() || api_version == 0 {
            return Err(Error(
                "registration must supply an Orb identity and positive API version".into(),
            ));
        }
        let mut orb = Orb::new(name, api_version);
        orb.services = self.services(name)?;
        let mut requirements = BTreeMap::<String, Requirement>::new();
        let mut host_imports = Vec::new();
        let mut denied_wasi = BTreeSet::new();
        let mut used = std::collections::BTreeSet::new();
        for (binding, interface) in self.provided_imports()? {
            let contract = interface.contract.clone().ok_or_else(|| {
                Error("anonymous import needs an explicit provider mapping".into())
            })?;
            let selected = bindings
                .get(binding)
                .ok_or_else(|| Error(format!("missing provider for {binding}")))?;
            used.insert(binding.to_owned());
            let reference = self.references().get(binding);
            if (guest::reserved(&contract) || self.state_for_binding(binding).is_some())
                != matches!(selected, Binding::Kernel)
            {
                return Err(Error(format!(
                    "{binding}: kernel interfaces bind to the kernel and nothing else does"
                )));
            }
            match selected {
                Binding::Host { .. } | Binding::Kernel | Binding::Hook if reference.is_some() => {
                    return Err(Error(format!(
                        "{binding}: a reference view requires an Orb provider"
                    )));
                }
                Binding::Denied => {
                    self.check_denied_import(binding, interface)?;
                    if contract.starts_with("wasi:") {
                        denied_wasi.insert(contract);
                    }
                }
                Binding::Kernel => {
                    if !guest::serves(&contract) && self.state_for_binding(binding).is_none() {
                        return Err(Error(format!(
                            "{binding}: the kernel serves only {}",
                            guest::IMPORTS.join(", ")
                        )));
                    }
                }
                Binding::Hook => {
                    let declared = self.model().exports.iter().any(|entry| {
                        matches!(&entry.item, Item::Interface(exported)
                            if exported.contract.as_deref() == Some(contract.as_str()))
                    });
                    if !declared {
                        return Err(Error(format!(
                            "{binding}: a hook import runs a hook this world declares, so the world must export the same interface"
                        )));
                    }
                }
                Binding::Host { provider } => {
                    if provider.trim().is_empty() {
                        return Err(Error(format!("empty host provider for {binding}")));
                    }
                    // The reserved ingress provider grants nothing beyond request and response
                    // types, and exists only for a world that serves incoming HTTP.
                    if provider == INGRESS_PROVIDER
                        && (!contract.starts_with("wasi:http/types@") || self.ingress().is_none())
                    {
                        return Err(Error(format!(
                            "{binding}: the incoming HTTP provider binds only wasi:http/types of a handler world"
                        )));
                    }
                    host_imports.push(HostImport {
                        binding: binding.to_owned(),
                        contract,
                        provider: provider.clone(),
                    });
                }
                Binding::Orb { name, api_version } => {
                    if name.trim().is_empty() || *api_version == 0 {
                        return Err(Error(format!("invalid Orb provider for {binding}")));
                    }
                    // A reference view requires the provider service it addresses, with methods
                    // and digest derived from its resource methods once `self` is removed.
                    let (contract, signature, methods) = match reference {
                        Some(reference) => (
                            reference.interface.clone(),
                            reference.signature.clone(),
                            reference.methods.values().cloned().collect(),
                        ),
                        None => (
                            contract,
                            self.digest(interface)?,
                            interface
                                .functions
                                .iter()
                                .map(|function| function.name.clone())
                                .collect(),
                        ),
                    };
                    let service = service_name(name, &contract);
                    let requirement =
                        requirements
                            .entry(name.clone())
                            .or_insert_with(|| Requirement {
                                signatures: Default::default(),
                                hook_signatures: Default::default(),
                                orb: name.clone(),
                                api_version: *api_version,
                                methods: BTreeMap::new(),
                                hooks: Default::default(),
                            });
                    if requirement.api_version != *api_version {
                        return Err(Error(format!(
                            "inconsistent API version for provider {name}"
                        )));
                    }
                    // A plain import and a reference view may require the same service only
                    // with an identical derived signature.
                    if requirement
                        .signatures
                        .get(&service)
                        .is_some_and(|previous| *previous != signature)
                    {
                        return Err(Error(format!(
                            "{binding}: another import requires {service} with a different signature"
                        )));
                    }
                    requirement.signatures.insert(service.clone(), signature);
                    requirement.methods.insert(service, methods);
                }
            }
        }
        if let Some(unused) = bindings.keys().find(|name| !used.contains(*name)) {
            return Err(Error(format!("unused provider binding {unused}")));
        }
        // A kernel interface is declared through the export and used through the import: one
        // without the other is a world that can never work. An import paired with several
        // exports, as `resources` is, is checked once.
        let imports: BTreeSet<&str> = guest::PAIRS.iter().map(|(import, _)| *import).collect();
        for import in imports {
            let exports: Vec<&str> = guest::PAIRS
                .iter()
                .filter(|(paired, _)| *paired == import)
                .map(|(_, export)| *export)
                .collect();
            let exported = exports
                .iter()
                .any(|export| guest::exports(self.model(), export));
            if guest::imports(self.model(), import) != exported {
                return Err(Error(format!(
                    "a world importing {import} exports {}, and the other way round",
                    exports.join(" or ")
                )));
            }
        }
        orb.requires = requirements.into_values().collect();
        Ok(Plan {
            orb,
            host_imports,
            denied_wasi,
            ingress: self.ingress().map(str::to_owned),
        })
    }

    /// Imports that need a provider: interfaces with functions or resources, in world order.
    pub(crate) fn provided_imports(&self) -> Result<Vec<(&str, &Interface)>, Error> {
        let mut imports = Vec::new();
        for Entry { key, item } in &self.model().imports {
            match item {
                Item::Interface(interface) if interface.callable() => {
                    imports.push((key.as_str(), interface));
                }
                Item::Interface(_) | Item::Type(_) => {}
                Item::Function(_) => {
                    return Err(Error(
                        "world function imports need an explicit provider mapping".into(),
                    ));
                }
            }
        }
        Ok(imports)
    }
}

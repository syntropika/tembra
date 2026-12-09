//! Allocate names in a state interface before rendering its WIT and Rust bindings.
use super::{Case, NodeKind, Schema, Ty};
use crate::{Shape, wit};
use heck::ToUpperCamelCase;
use proc_macro2::Span;
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use syn::Ident;

/// Local spellings of author types and generated records and variants.
#[derive(Default)]
pub(super) struct Names {
    pub(super) nodes: Vec<String>,
    pub(super) consumed: Vec<String>,
    helpers: BTreeMap<String, String>,
    cases: BTreeMap<(usize, String), String>,
    initial_refusal: String,
}

struct Source {
    name: String,
    qualifier: String,
    description: String,
    span: Span,
    imported: bool,
}

/// Find the service types used by any state and give their definitions a shared owner.
pub(crate) fn shared<'a>(
    schemas: &[Schema],
    shapes: &[Shape],
    placement: &'a BTreeMap<String, Ident>,
    interfaces: &mut BTreeMap<String, &'a Ident>,
) -> syn::Result<BTreeMap<String, String>> {
    let reached: BTreeSet<_> = schemas
        .iter()
        .flat_map(|schema| schema.nodes.iter().map(|node| (node.scope, &node.ident)))
        .collect();
    let mut shared = BTreeMap::new();
    let mut claimed = BTreeSet::new();
    for shape in shapes
        .iter()
        .filter(|shape| reached.contains(&(shape.scope, &shape.ident)))
    {
        let name = shape.ident.to_string();
        let owner = &placement[&name];
        let interface = format!("{}-types", wit::kebab(owner));
        if claimed.insert(interface.clone()) && interfaces.contains_key(&interface) {
            return Err(syn::Error::new(
                owner.span(),
                format!(
                    "the WIT state types of `{owner}` need interface `{interface}`, which is already defined; rename the conflicting interface"
                ),
            ));
        }
        interfaces.insert(interface.clone(), owner);
        shared.insert(name, interface);
    }
    Ok(shared)
}

impl Schema {
    /// Reuse existing WIT definitions and allocate the names visible in this state.
    pub(crate) fn resolve_names(
        &mut self,
        shapes: &[Shape],
        shared: &BTreeMap<String, String>,
        modules: &[Vec<Ident>],
    ) -> syn::Result<()> {
        let placed: BTreeMap<_, _> = shapes
            .iter()
            .filter_map(|shape| {
                let name = shape.ident.to_string();
                Some(((shape.scope, name.clone()), shared.get(&name)?.clone()))
            })
            .collect();
        let mut sources = Vec::new();
        for node in &mut self.nodes {
            let name = wit::kebab(&node.ident);
            if let Some(problem) = wit::name_problem(&name) {
                return Err(syn::Error::new(
                    node.ident.span(),
                    format!(
                        "WIT state type `{}` has no WIT name: `{name}` {problem}",
                        node.ident
                    ),
                ));
            }
            node.owner = placed.get(&(node.scope, node.ident.to_string())).cloned();
            let module = &modules[node.scope];
            let qualifier = node.owner.clone().unwrap_or_else(|| {
                if module.is_empty() {
                    "state".into()
                } else {
                    module.iter().map(wit::kebab).collect::<Vec<_>>().join("-")
                }
            });
            let path = crate::from_root(module, &node.ident);
            sources.push(Source {
                name,
                qualifier,
                description: format!("Rust type `{}`", path.to_string().replace(" :: ", "::")),
                span: node.ident.span(),
                imported: node.owner.is_some(),
            });
        }
        for consumed in &self.consumed {
            let (interface, _) = consumed
                .identity
                .split_once('@')
                .expect("versioned interface");
            let (_, qualifier) = interface.split_once('/').expect("interface identity");
            sources.push(Source {
                name: consumed.name.clone(),
                qualifier: qualifier.to_owned(),
                description: format!("WIT type `{}` of {}", consumed.name, consumed.identity),
                span: consumed.ident.span(),
                imported: true,
            });
        }

        // Source names take precedence over generated data helpers. Fixed callback names keep
        // their ABI spelling, so only a colliding source name needs an interface or module prefix.
        let mut occupied = ["current", "read", "apply"]
            .map(|name| (key(name), format!("the callback `{name}`")))
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        let mut counts = BTreeMap::<_, (usize, usize)>::new();
        for source in &sources {
            let (total, imported) = counts.entry(key(&source.name)).or_default();
            *total += 1;
            *imported += usize::from(source.imported);
        }
        let qualify: Vec<_> = sources
            .iter()
            .enumerate()
            .map(|(index, source)| {
                let name = key(&source.name);
                let (total, imported) = counts[&name];
                let keep_imported = source.imported && imported == 1;
                (total > 1 && !keep_imported)
                    || occupied.contains_key(&name)
                    || (index == 0 && matches!(name.as_str(), "Initial" | "Validate"))
            })
            .collect();

        let interface = self.binding_name();
        for (source, qualify) in sources.iter().zip(&qualify) {
            if !qualify {
                occupied.insert(key(&source.name), source.description.clone());
            }
        }
        let mut local = Vec::new();
        for (source, qualify) in sources.into_iter().zip(qualify) {
            let mut name = source.name;
            if qualify {
                name = format!("{}-{name}", source.qualifier).to_ascii_lowercase();
                claim(
                    &interface,
                    &mut occupied,
                    &name,
                    &source.description,
                    source.span,
                )?;
            }
            local.push(name);
        }
        self.names.consumed = local.split_off(self.nodes.len());
        self.names.nodes = local;

        let mut helpers = vec![
            "cursor".into(),
            "snapshot".into(),
            "patch".into(),
            "commit".into(),
            "failure".into(),
            "refusal".into(),
        ];
        for field in &self.fields {
            let name = wit::kebab(&field.ident);
            helpers.push(format!("{name}-change"));
            if matches!(field.ty, Ty::List(_)) {
                helpers.push(format!("{name}-entry"));
            }
        }
        // Reserve all conventional helper names before renaming any of them.
        let mut clashes = Vec::new();
        for name in helpers {
            let description = format!("the state helper `{name}`");
            if let Entry::Vacant(slot) = occupied.entry(key(&name)) {
                slot.insert(description);
            } else {
                clashes.push((name, description));
            }
        }
        for (name, description) in clashes {
            let qualified = format!("state-{name}");
            claim(
                &interface,
                &mut occupied,
                &qualified,
                &description,
                self.service.span(),
            )?;
            self.names.helpers.insert(name, qualified);
        }
        for (id, node) in self.nodes.iter().enumerate() {
            if node.owner.is_some() {
                continue;
            }
            if let NodeKind::Enum(cases) = &node.kind {
                for (case, payload) in cases {
                    if matches!(payload, Case::Fields(_)) {
                        let case_name = wit::kebab(case);
                        let mut name = format!("{}-{case_name}", self.name(id));
                        if occupied.contains_key(&key(&name)) {
                            name = format!("state-{name}");
                        }
                        claim(
                            &interface,
                            &mut occupied,
                            &name,
                            &format!("the payload of `{}::{case}`", node.ident),
                            case.span(),
                        )?;
                        self.names.cases.insert((id, case_name), name);
                    }
                }
            }
        }
        self.names.initial_refusal = if self.name(0) == "initial-refusal" {
            "state-initial-refusal"
        } else {
            "initial-refusal"
        }
        .into();
        Ok(())
    }

    /// Name a protocol helper, with a prefix only when its preferred spelling is taken.
    pub(crate) fn helper<'a>(&'a self, name: &'a str) -> &'a str {
        self.names.helpers.get(name).map_or(name, String::as_str)
    }

    /// Name the initializer's refusal variant in its separate namespace.
    pub(crate) fn initial_refusal(&self) -> &str {
        &self.names.initial_refusal
    }

    /// Name a variant case's payload record in the interface that defines it.
    pub(super) fn case_name(&self, id: usize, case: &Ident) -> String {
        if self.nodes[id].owner.is_some() {
            wit::case_record(&self.nodes[id].ident, case)
        } else {
            self.names.cases[&(id, wit::kebab(case))].clone()
        }
    }
}

/// Compare names as they appear in generated Rust and TypeScript as well as in WIT.
fn key(name: &str) -> String {
    name.to_upper_camel_case()
}

/// Refuse a qualified name already reserved by another definition or protocol item.
fn claim(
    interface: &str,
    occupied: &mut BTreeMap<String, String>,
    name: &str,
    description: &str,
    span: Span,
) -> syn::Result<()> {
    if let Some(problem) = wit::name_problem(name) {
        return Err(syn::Error::new(
            span,
            format!("{description} has no WIT state name: `{name}` {problem}"),
        ));
    }
    if let Some(other) = occupied.insert(key(name), description.to_owned()) {
        return Err(syn::Error::new(
            span,
            format!(
                "WIT state interface `{interface}` cannot name {description} as `{name}`: it also names {other}; rename one of them"
            ),
        ));
    }
    Ok(())
}

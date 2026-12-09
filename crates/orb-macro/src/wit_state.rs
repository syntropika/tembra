//! Independent, scoped state schemas and structural codecs. Author serialization is unrelated.
mod analysis;
mod mirror;
mod names;
mod render;

pub(crate) use analysis::analyze;
pub(crate) use mirror::mirrors;
pub(crate) use names::shared;

pub(crate) mod consumed;

use crate::wit;
use quote::format_ident;
use std::collections::BTreeMap;
use syn::Ident;

/// One portable value within a state's independently scoped graph.
#[derive(Clone)]
pub(crate) enum Ty {
    Primitive(String),
    String,
    List(Box<Ty>),
    Option(Box<Ty>),
    Tuple(Vec<Ty>),
    Result(Option<Box<Ty>>, Option<Box<Ty>>),
    Named(usize),
    /// A type of an interface the world imports, by its index in `Schema::consumed`.
    Consumed(usize),
}

/// A record, variant, enum or flags of an imported interface that a state holds: the bindings'
/// type itself in both builds, which the state's interface `use`s under a local name.
pub(crate) struct Consumed {
    /// The identity of the interface that defines the type.
    pub(crate) identity: String,
    /// The module the Orb module re-exports for the interface.
    pub(crate) module: Ident,
    /// The bindings' name of the type.
    pub(crate) ident: Ident,
    /// The type's WIT name, which `foreign` reads from the interface.
    pub(crate) name: String,
    /// Whether the type holds a string or a list, which the bindings pass by reference.
    pub(crate) allocates: bool,
    /// The in-place normalization of floats reached by this binding.
    pub(crate) normalize: Option<proc_macro2::TokenStream>,
}

/// An author field and its resolved portable value type.
#[derive(Clone)]
pub(crate) struct Field {
    pub(crate) ident: Ident,
    pub(crate) ty: Ty,
}

/// A local data definition, keyed by its declaring scope in the state graph.
pub(crate) struct Node {
    pub(crate) ident: Ident,
    pub(crate) scope: usize,
    pub(crate) kind: NodeKind,
    /// The package interface that already defines this type, if it enters the service WIT.
    owner: Option<String>,
}

/// The fields or cases copied into the state's imported WIT interface.
pub(crate) enum NodeKind {
    Record(Vec<Field>),
    Enum(Vec<(Ident, Case)>),
}

/// The payload carried by an enum or variant case.
pub(crate) enum Case {
    None,
    Value(Ty),
    Fields(Vec<Field>),
}

/// One service's state graph, with node zero as its root record.
pub(crate) struct Schema {
    pub(crate) fields: Vec<Field>,
    pub(crate) nodes: Vec<Node>,
    pub(crate) consumed: Vec<Consumed>,
    service: Ident,
    names: names::Names,
}

impl Schema {
    /// The service whose objects own this state.
    pub(crate) fn service(&self) -> &Ident {
        &self.service
    }

    /// Name the service's imported state interface.
    pub(crate) fn binding_name(&self) -> String {
        format!("state-{}", wit::kebab(&self.service))
    }

    /// Name the service's exported initialization interface.
    pub(crate) fn init_name(&self) -> String {
        format!("{}-init", self.binding_name())
    }

    /// Qualify the imported interface with the Orb's package and version.
    pub(crate) fn binding_identity(&self, package: &str) -> String {
        identity(package, &self.binding_name())
    }

    /// Qualify the initializer with the Orb's package and version.
    pub(crate) fn init_identity(&self, package: &str) -> String {
        identity(package, &self.init_name())
    }

    /// Select borrowed patch arguments when any field carries allocated data.
    pub(crate) fn patch_borrowed(&self) -> bool {
        self.fields.iter().any(|field| self.borrowed(&field.ty))
    }

    /// Detect allocation-bearing values using the same ownership rule as wit-bindgen.
    fn borrowed(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Primitive(_) => false,
            Ty::String | Ty::List(_) => true,
            Ty::Option(inner) => self.borrowed(inner),
            Ty::Tuple(items) => items.iter().any(|item| self.borrowed(item)),
            Ty::Result(ok, err) => ok.iter().chain(err.iter()).any(|side| self.borrowed(side)),
            Ty::Consumed(index) => self.consumed[*index].allocates,
            Ty::Named(id) => match &self.nodes[*id].kind {
                NodeKind::Record(fields) => fields.iter().any(|field| self.borrowed(&field.ty)),
                NodeKind::Enum(cases) => cases.iter().any(|(_, case)| match case {
                    Case::None => false,
                    Case::Value(ty) => self.borrowed(ty),
                    Case::Fields(fields) => fields.iter().any(|field| self.borrowed(&field.ty)),
                }),
            },
        }
    }

    /// Set the WIT name and the ownership of each consumed type from the interfaces that define
    /// them, by identity and bindings' name.
    pub(crate) fn define_consumed(
        &mut self,
        defined: &BTreeMap<(String, String), (String, bool)>,
        parsed: &wit::Parsed,
    ) -> syn::Result<()> {
        for consumed in &mut self.consumed {
            if let Some((name, allocates)) =
                defined.get(&(consumed.identity.clone(), consumed.ident.to_string()))
            {
                consumed.name.clone_from(name);
                consumed.allocates = *allocates;
                consumed.normalize = wit::state_normalizer(parsed, &consumed.identity, name)?;
            }
        }
        Ok(())
    }

    /// The name of this state's normalization function for a consumed binding.
    pub(crate) fn consumed_normalizer(&self, index: usize) -> Ident {
        format_ident!(
            "__tembra_{}_normalize_consumed_{index}",
            self.binding_name().replace('-', "_")
        )
    }

    /// The common normalization functions used by the native and guest codecs.
    pub(crate) fn consumed_normalizers(&self) -> impl Iterator<Item = proc_macro2::TokenStream> {
        self.consumed.iter().enumerate().filter_map(|(index, consumed)| {
            let body = consumed.normalize.as_ref()?;
            let function = self.consumed_normalizer(index);
            let ty = self.consumed_path(index, 0);
            Some(quote::quote! {
                /// Refuse non-finite floats and normalize negative zero in this binding.
                #[allow(dead_code)]
                fn #function(value: &mut #ty) -> ::core::result::Result<(), __tembra_state::String> {
                    extern crate alloc;
                    #body
                    ::core::result::Result::Ok(())
                }
            })
        })
    }

    /// The path of a consumed type from a module `depth` levels below the Orb module.
    pub(crate) fn consumed_path(&self, index: usize, depth: usize) -> proc_macro2::TokenStream {
        let consumed = &self.consumed[index];
        let root = crate::supers(depth);
        let module = &consumed.module;
        let ident = &consumed.ident;
        quote::quote! { #root #module::#ident }
    }

    /// Name the root type generated by the state's bindings.
    pub(crate) fn root_mirror(&self) -> Ident {
        self.mirror(0)
    }

    /// Read a definition's local name in the state interface.
    fn name(&self, id: usize) -> &str {
        &self.names.nodes[id]
    }

    /// The local name under which the state's interface `use`s a consumed type.
    fn consumed_name(&self, index: usize) -> &str {
        &self.names.consumed[index]
    }

    /// Name a definition as wit-bindgen spells it in the state bindings.
    fn mirror(&self, id: usize) -> Ident {
        crate::type_ident(self.name(id))
    }
}

/// Qualify one generated interface without changing the package's version.
fn identity(package: &str, name: &str) -> String {
    let (package, version) = package.split_once('@').expect("versioned package");
    format!("{package}/{name}@{version}")
}

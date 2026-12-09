//! Resolve each state into an independent graph of local portable types.
use super::{Case, Consumed, Field, Node, NodeKind, Schema, Ty};
use crate::{Candidate, Payload, ShapeKind, State, foreign, wit};
use std::collections::{BTreeMap, BTreeSet};
use syn::{Ident, Type, spanned::Spanned};

/// Resolve state roots without sharing names between their service scopes.
pub(crate) fn analyze(
    states: &[State],
    candidates: &[Candidate],
    modules: &foreign::Modules,
) -> syn::Result<Vec<Schema>> {
    states
        .iter()
        .map(|state| {
            let mut builder = Builder {
                candidates,
                modules,
                nodes: Vec::new(),
                ids: BTreeMap::new(),
                active: BTreeSet::new(),
                consumed: Vec::new(),
            };
            builder.node(&state.ident, state.scope)?;
            let fields = match &builder.nodes[0].kind {
                NodeKind::Record(fields) => fields.clone(),
                _ => unreachable!(),
            };
            Ok(Schema {
                fields,
                nodes: builder.nodes,
                consumed: builder.consumed,
                service: state.service.clone().expect("resolved state owner"),
                names: Default::default(),
            })
        })
        .collect()
}

/// Track resolved nodes and the active path used to reject recursive definitions.
struct Builder<'a> {
    candidates: &'a [Candidate],
    modules: &'a foreign::Modules,
    nodes: Vec<Node>,
    ids: BTreeMap<(usize, String), usize>,
    active: BTreeSet<(usize, String)>,
    consumed: Vec<Consumed>,
}

impl Builder<'_> {
    /// Resolve one local definition and visit its fields before completing the node.
    fn node(&mut self, ident: &Ident, scope: usize) -> syn::Result<usize> {
        let key = (scope, ident.to_string());
        if self.active.contains(&key) {
            return Err(syn::Error::new(
                ident.span(),
                "WIT state cannot contain recursive types",
            ));
        }

        if let Some(id) = self.ids.get(&key) {
            return Ok(*id);
        }

        let candidate = self
            .candidates
            .iter()
            .find(|candidate| candidate.ident == *ident && candidate.scope == scope)
            .ok_or_else(|| unsupported(ident.span(), &ident.to_string()))?;
        crate::unconditional(&candidate.item)?;
        crate::wit_named(&candidate.item)?;
        let shape = candidate.translate(self.modules)?;

        let id = self.nodes.len();
        self.ids.insert(key.clone(), id);
        self.active.insert(key.clone());
        self.nodes.push(Node {
            ident: ident.clone(),
            scope,
            kind: NodeKind::Record(Vec::new()),
            owner: None,
        });

        let kind = match shape.kind {
            ShapeKind::Record(fields) => NodeKind::Record(self.fields(fields, scope)?),
            ShapeKind::Enum(cases) => {
                NodeKind::Enum(cases.into_iter().map(|case| (case, Case::None)).collect())
            }
            ShapeKind::Variant(cases) => NodeKind::Enum(
                cases
                    .into_iter()
                    .map(|(ident, payload)| {
                        Ok((
                            ident,
                            match payload {
                                Payload::None => Case::None,
                                Payload::Unnamed(inner) => Case::Value(self.ty(&inner, scope)?),
                                Payload::Named(fields) => Case::Fields(self.fields(fields, scope)?),
                            },
                        ))
                    })
                    .collect::<syn::Result<_>>()?,
            ),
        };

        self.nodes[id].kind = kind;
        self.active.remove(&key);
        Ok(id)
    }

    /// Resolve each field in the scope that declares its author type.
    fn fields(&mut self, fields: Vec<(Ident, Type)>, scope: usize) -> syn::Result<Vec<Field>> {
        fields
            .into_iter()
            .map(|(ident, ty)| {
                Ok(Field {
                    ident,
                    ty: self.ty(&ty, scope)?,
                })
            })
            .collect()
    }

    /// Resolve portable containers and locally declared types without a Serde fallback.
    fn ty(&mut self, ty: &Type, scope: usize) -> syn::Result<Ty> {
        if let Type::Path(path) = ty
            && let Some(last) = path.path.segments.last()
            && refused(&last.ident.to_string())
        {
            return Err(unsupported(ty.span(), &last.ident.to_string()));
        }
        self.modules.resolved(ty, scope)?;

        if let Type::Tuple(tuple) = ty {
            if tuple.elems.is_empty() {
                return Err(syn::Error::new(
                    ty.span(),
                    "WIT state fields cannot be unit",
                ));
            }
            return Ok(Ty::Tuple(
                tuple
                    .elems
                    .iter()
                    .map(|inner| self.ty(inner, scope))
                    .collect::<syn::Result<_>>()?,
            ));
        }

        let Type::Path(path) = ty else {
            return Err(syn::Error::new(
                ty.span(),
                "WIT state fields require owned portable WIT values",
            ));
        };
        let last = path.path.segments.last().expect("path segment");
        let name = self
            .modules
            .module_type(ty, scope)
            .map(|(ident, _)| ident.to_string())
            .unwrap_or_else(|| last.ident.to_string());
        if matches!(last.arguments, syn::PathArguments::None)
            && let Some((ident, declared_scope)) = self.modules.module_type(ty, scope)
            && self
                .candidates
                .iter()
                .any(|candidate| candidate.ident == ident && candidate.scope == declared_scope)
        {
            return self.node(&ident, declared_scope).map(Ty::Named);
        }

        if matches!(last.arguments, syn::PathArguments::None) {
            if matches!(
                name.as_str(),
                "bool"
                    | "u8"
                    | "u16"
                    | "u32"
                    | "u64"
                    | "i8"
                    | "i16"
                    | "i32"
                    | "i64"
                    | "f32"
                    | "f64"
                    | "char"
            ) {
                return Ok(Ty::Primitive(name));
            }
            if name == "String" {
                return Ok(Ty::String);
            }
        }

        if matches!(name.as_str(), "Vec" | "Option")
            && let syn::PathArguments::AngleBracketed(args) = &last.arguments
            && let [syn::GenericArgument::Type(inner)] = args.args.iter().collect::<Vec<_>>()[..]
        {
            let inner = self.ty(inner, scope)?;
            if name == "Option" && matches!(inner, Ty::Option(_)) {
                return Err(syn::Error::new(
                    ty.span(),
                    "WIT state cannot contain nested options; use an explicit enum",
                ));
            }
            return Ok(if name == "Vec" {
                Ty::List(Box::new(inner))
            } else {
                Ty::Option(Box::new(inner))
            });
        }

        if name == "Result"
            && let syn::PathArguments::AngleBracketed(args) = &last.arguments
            && let [
                syn::GenericArgument::Type(ok),
                syn::GenericArgument::Type(err),
            ] = args.args.iter().collect::<Vec<_>>()[..]
        {
            let mut side = |ty: &Type| {
                if matches!(ty, Type::Tuple(tuple) if tuple.elems.is_empty()) {
                    Ok(None)
                } else {
                    self.ty(ty, scope).map(|inner| Some(Box::new(inner)))
                }
            };
            return Ok(Ty::Result(side(ok)?, side(err)?));
        }

        if let Some((ident, scope)) = self.modules.module_type(ty, scope) {
            return self.node(&ident, scope).map(Ty::Named);
        }

        // `foreign` checks the type in its interface: its role there and the data it holds.
        if let Some(named) = self.modules.named(ty, scope) {
            let identity = &named.interface.identity;
            let index = match self.consumed.iter().position(|consumed| {
                consumed.identity == *identity && consumed.ident == named.ident
            }) {
                Some(index) => index,
                None => {
                    self.consumed.push(Consumed {
                        identity: identity.clone(),
                        module: named.module.clone(),
                        ident: named.ident.clone(),
                        name: wit::kebab(&named.ident),
                        allocates: true,
                        normalize: None,
                    });
                    self.consumed.len() - 1
                }
            };
            return Ok(Ty::Consumed(index));
        }

        Err(unsupported(ty.span(), &name))
    }
}

/// Whether `name` is a common Rust type a state cannot hold, refused before its path resolves.
fn refused(name: &str) -> bool {
    matches!(
        name,
        "HashMap"
            | "BTreeMap"
            | "IndexMap"
            | "HashSet"
            | "BTreeSet"
            | "u128"
            | "i128"
            | "usize"
            | "isize"
            | "Box"
            | "Rc"
            | "Arc"
    )
}

/// The refusal of a type that a state cannot hold, with the alternative for the common shapes.
fn unsupported(span: proc_macro2::Span, name: &str) -> syn::Error {
    let message = match name {
        "HashMap" | "BTreeMap" | "IndexMap" | "HashSet" | "BTreeSet" => format!(
            "a state cannot hold a `{name}`: WIT has no map, and key order and duplicate keys have no defined round trip; use a `Vec<(K, V)>` or a list of entry records"
        ),
        "u128" | "i128" => format!(
            "a state cannot hold a `{name}`: WIT has no 128-bit integer; use `(u64, u64)` or a record, and a `String` for a UUID"
        ),
        "usize" | "isize" => format!(
            "a state cannot hold a `{name}`: its width differs between native and wasm32 builds; use `u32` or `u64`"
        ),
        "Value" => String::from(
            "a state cannot hold free JSON: it has no structural schema and no typed TypeScript value; hold the JSON text in a `String`",
        ),
        "Box" | "Rc" | "Arc" => format!(
            "a state cannot hold a `{name}`: WIT has no recursive or shared values; use a list of records with indices"
        ),
        _ => String::from(
            "a state holds the records, variants and enums of its module, those of an interface the world imports, and portable WIT values; this type is none of them",
        ),
    };
    syn::Error::new(span, message)
}

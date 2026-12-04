//! Resolve each state into an independent graph of local portable types.
use super::{Case, Field, Node, NodeKind, Schema, Ty};
use crate::{Candidate, Payload, ShapeKind, State, foreign};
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
            };
            builder.node(&state.ident, state.scope)?;
            let fields = match &builder.nodes[0].kind {
                NodeKind::Record(fields) => fields.clone(),
                _ => unreachable!(),
            };
            Ok(Schema {
                fields,
                nodes: builder.nodes,
                service: state.service.clone().expect("resolved state owner"),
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
}

impl Builder<'_> {
    /// Resolve one local definition and visit its fields before completing the node.
    fn node(&mut self, ident: &Ident, scope: usize) -> syn::Result<usize> {
        let key = (scope, ident.to_string());
        if self.active.contains(&key) {
            return Err(syn::Error::new(
                ident.span(),
                "typed state cannot contain recursive types",
            ));
        }

        if let Some(id) = self.ids.get(&key) {
            return Ok(*id);
        }

        let candidate = self
            .candidates
            .iter()
            .find(|candidate| candidate.ident == *ident && candidate.scope == scope)
            .ok_or_else(|| {
                syn::Error::new(
                    ident.span(),
                    "typed state requires locally declared records and enums; resources, maps, external types and free JSON are unsupported",
                )
            })?;
        crate::unconditional(&candidate.item)?;
        let shape = candidate.translate(self.modules)?;

        let id = self.nodes.len();
        self.ids.insert(key.clone(), id);
        self.active.insert(key.clone());
        self.nodes.push(Node {
            ident: ident.clone(),
            scope,
            kind: NodeKind::Record(Vec::new()),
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
        self.modules.resolved(ty, scope)?;

        if let Type::Tuple(tuple) = ty {
            if tuple.elems.is_empty() {
                return Err(syn::Error::new(
                    ty.span(),
                    "typed state fields cannot be unit",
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
                "typed state fields require owned portable WIT values",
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
                    "typed state cannot contain nested options; use an explicit enum",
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

        Err(syn::Error::new_spanned(
            ty,
            "typed state requires locally declared records and enums; resources, maps, external types and free JSON are unsupported",
        ))
    }
}

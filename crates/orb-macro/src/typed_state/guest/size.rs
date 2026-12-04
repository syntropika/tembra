//! Measure the memory owned by one generated guest snapshot without author traits.
use crate::typed_state::{Case, Field, NodeKind, Schema, Ty};
use crate::wit;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Ident;

#[cfg(test)]
#[path = "size_tests.rs"]
mod tests;

/// Emit an inline snapshot size and the capacities of all its owned allocations.
pub(super) fn code(schema: &Schema) -> TokenStream {
    let mut allocation_nodes = vec![None; schema.nodes.len()];
    for id in 0..schema.nodes.len() {
        node_has_heap(schema, id, &mut allocation_nodes);
    }
    let sizer = Sizer {
        schema,
        allocation_nodes: allocation_nodes.into_iter().map(Option::unwrap).collect(),
    };
    let heap = sizer.subtree(&Ty::Named(0), quote! { &snapshot.value });
    let helpers = schema.nodes.iter().enumerate().filter_map(|(id, node)| {
        if !sizer.allocation_nodes[id] {
            return None;
        }
        let name = heap_name(id);
        let mirror = mirror_name(schema, id);
        let heap = sizer.node(&node.kind, quote! { value }, &mirror);
        Some(quote! {
            /// Count allocations owned by this copied state definition.
            fn #name(value: &bindings::#mirror) -> usize {
                #heap
            }
        })
    });
    quote! {
        /// Count inline storage and owned capacities with saturating arithmetic.
        pub(crate) fn snapshot_size(snapshot: &bindings::Snapshot) -> usize {
            let _ = snapshot;
            ::core::mem::size_of::<bindings::Snapshot>().saturating_add(#heap)
        }

        #(#helpers)*
    }
}

/// Resolve each copied node's allocation property once over the acyclic schema graph.
fn node_has_heap(schema: &Schema, id: usize, memo: &mut [Option<bool>]) -> bool {
    if let Some(allocated) = memo[id] {
        return allocated;
    }
    let allocated = match &schema.nodes[id].kind {
        NodeKind::Record(fields) => fields
            .iter()
            .any(|field| type_has_heap(schema, &field.ty, memo)),
        NodeKind::Enum(cases) => cases.iter().any(|(_, case)| match case {
            Case::None => false,
            Case::Value(ty) => type_has_heap(schema, ty, memo),
            Case::Fields(fields) => fields
                .iter()
                .any(|field| type_has_heap(schema, &field.ty, memo)),
        }),
    };
    memo[id] = Some(allocated);
    allocated
}

/// Detect allocation-bearing containers and follow copied data definitions.
fn type_has_heap(schema: &Schema, ty: &Ty, memo: &mut [Option<bool>]) -> bool {
    match ty {
        Ty::Primitive(_) => false,
        Ty::String | Ty::List(_) => true,
        Ty::Option(inner) => type_has_heap(schema, inner, memo),
        Ty::Tuple(items) => items.iter().any(|ty| type_has_heap(schema, ty, memo)),
        Ty::Result(ok, err) => ok
            .iter()
            .chain(err.iter())
            .any(|ty| type_has_heap(schema, ty, memo)),
        Ty::Named(id) => node_has_heap(schema, *id, memo),
    }
}

/// Name allocation helpers within one state interface's private cache module.
fn heap_name(id: usize) -> Ident {
    format_ident!("__tembra_state_heap_{id}")
}

/// Follow the private Schema::mirror naming used by the copied WIT bindings.
fn mirror_name(schema: &Schema, id: usize) -> Ident {
    if id == 0 {
        schema.root_mirror()
    } else {
        format_ident!("StateType{id}")
    }
}

/// Generate heap-only counts because containing records and vector slots count inline data.
struct Sizer<'a> {
    schema: &'a Schema,
    allocation_nodes: Vec<bool>,
}

impl Sizer<'_> {
    /// Check the memoized allocation property before emitting any traversal.
    fn has_heap(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Primitive(_) => false,
            Ty::String | Ty::List(_) => true,
            Ty::Option(inner) => self.has_heap(inner),
            Ty::Tuple(items) => items.iter().any(|ty| self.has_heap(ty)),
            Ty::Result(ok, err) => ok.iter().chain(err.iter()).any(|ty| self.has_heap(ty)),
            Ty::Named(id) => self.allocation_nodes[*id],
        }
    }

    /// Sum only allocated fields while preserving their bindings' Rust field names.
    fn fields(&self, fields: &[Field], value: TokenStream) -> TokenStream {
        sum(fields.iter().filter_map(|field| {
            if !self.has_heap(&field.ty) {
                return None;
            }
            let key = crate::rust_ident(&wit::kebab(&field.ident));
            Some(self.subtree(&field.ty, quote! { &(#value).#key }))
        }))
    }

    /// Count record allocations or the active payload of a copied variant.
    fn node(&self, kind: &NodeKind, value: TokenStream, mirror: &Ident) -> TokenStream {
        match kind {
            NodeKind::Record(fields) => self.fields(fields, value),
            NodeKind::Enum(cases) => {
                let arms = cases.iter().map(|(case, payload)| {
                    let case = crate::camel_ident(&wit::kebab(case));
                    let (pattern, size) = match payload {
                        Case::None => (quote! { bindings::#mirror::#case }, quote! { 0usize }),
                        Case::Value(ty) if self.has_heap(ty) => (
                            quote! { bindings::#mirror::#case(item) },
                            self.subtree(ty, quote! { item }),
                        ),
                        Case::Fields(fields) if fields.iter().any(|f| self.has_heap(&f.ty)) => (
                            quote! { bindings::#mirror::#case(item) },
                            self.fields(fields, quote! { item }),
                        ),
                        _ => (quote! { bindings::#mirror::#case(_) }, quote! { 0usize }),
                    };
                    quote! { #pattern => #size, }
                });
                quote! {
                    match #value {
                        #(#arms)*
                    }
                }
            }
        }
    }

    /// Count owned capacities and omit element loops for statically allocation-free lists.
    fn subtree(&self, ty: &Ty, value: TokenStream) -> TokenStream {
        if !self.has_heap(ty) {
            return quote! { 0usize };
        }
        match ty {
            Ty::Primitive(_) => unreachable!("primitive state values own no allocation"),
            Ty::String => quote! { (#value).capacity() },
            Ty::Named(id) => {
                let name = heap_name(*id);
                quote! { #name(#value) }
            }
            Ty::List(inner) => {
                let element = self.mirror_type(inner);
                let allocation = quote! {
                    (#value).capacity().saturating_mul(::core::mem::size_of::<#element>())
                };
                if !self.has_heap(inner) {
                    return allocation;
                }
                let child = self.subtree(inner, quote! { item });
                quote! {
                    {
                        let mut bytes = #allocation;
                        for item in #value {
                            bytes = bytes.saturating_add(#child);
                        }
                        bytes
                    }
                }
            }
            Ty::Option(inner) => {
                let child = self.subtree(inner, quote! { item });
                quote! {
                    match #value {
                        ::core::option::Option::Some(item) => #child,
                        ::core::option::Option::None => 0usize,
                    }
                }
            }
            Ty::Tuple(items) => sum(items.iter().enumerate().filter_map(|(index, ty)| {
                if !self.has_heap(ty) {
                    return None;
                }
                let index = syn::Index::from(index);
                Some(self.subtree(ty, quote! { &(#value).#index }))
            })),
            Ty::Result(ok, err) => {
                let side = |ty: &Option<Box<Ty>>, tag: &str| {
                    let tag = format_ident!("{tag}");
                    match ty.as_ref().filter(|ty| self.has_heap(ty)) {
                        Some(ty) => {
                            let child = self.subtree(ty, quote! { item });
                            quote! { ::core::result::Result::#tag(item) => #child, }
                        }
                        None => quote! { ::core::result::Result::#tag(_) => 0usize, },
                    }
                };
                let ok = side(ok, "Ok");
                let err = side(err, "Err");
                quote! { match #value { #ok #err } }
            }
        }
    }

    /// Spell a list element's generated Rust type to count all reserved inline slots.
    fn mirror_type(&self, ty: &Ty) -> TokenStream {
        match ty {
            Ty::Primitive(name) => {
                let name = format_ident!("{name}");
                quote! { ::core::primitive::#name }
            }
            Ty::String => quote! { alloc::string::String },
            Ty::Named(id) => {
                let name = mirror_name(self.schema, *id);
                quote! { bindings::#name }
            }
            Ty::List(inner) => {
                let inner = self.mirror_type(inner);
                quote! { alloc::vec::Vec<#inner> }
            }
            Ty::Option(inner) => {
                let inner = self.mirror_type(inner);
                quote! { ::core::option::Option<#inner> }
            }
            Ty::Tuple(items) => {
                let items = items.iter().map(|ty| self.mirror_type(ty));
                quote! { (#(#items,)*) }
            }
            Ty::Result(ok, err) => {
                let side = |ty: &Option<Box<Ty>>| {
                    ty.as_ref()
                        .map_or_else(|| quote! { () }, |ty| self.mirror_type(ty))
                };
                let ok = side(ok);
                let err = side(err);
                quote! { ::core::result::Result<#ok, #err> }
            }
        }
    }
}

/// Add heap contributions without allowing an overflowing total to wrap below the budget.
fn sum(parts: impl Iterator<Item = TokenStream>) -> TokenStream {
    let parts: Vec<_> = parts.collect();
    if parts.is_empty() {
        return quote! { 0usize };
    }
    quote! {
        {
            let mut bytes = 0usize;
            #(bytes = bytes.saturating_add(#parts);)*
            bytes
        }
    }
}

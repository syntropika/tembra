//! Generate scoped conversions between author types and guest binding mirrors.
mod nodes;
mod value;

use super::{Node, Schema};
use crate::State;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Ident;

/// Resolve helper names and author paths shared by one state's conversions.
struct Conversion<'a> {
    schema: &'a Schema,
    modules: &'a [Vec<Ident>],
    method: Ident,
    decode: Ident,
}

/// Implement conversions in each declaring scope so private fields remain accessible.
pub(crate) fn mirrors(
    schema: &Schema,
    _state: &State,
    package: &str,
    modules: &[Vec<Ident>],
    facade: &Ident,
) -> Vec<(usize, TokenStream)> {
    let binding = schema.binding_identity(package);
    let imported = crate::hook_path(&binding);
    let conversion = Conversion {
        schema,
        modules,
        method: format_ident!(
            "__tembra_{}_mirror",
            schema.binding_name().replace('-', "_"),
        ),
        decode: format_ident!(
            "__tembra_{}_author",
            schema.binding_name().replace('-', "_"),
        ),
    };

    schema
        .nodes
        .iter()
        .enumerate()
        .map(|(id, node)| conversion.node(id, node, &imported, facade))
        .collect()
}

impl Conversion<'_> {
    /// Generate one definition's methods beside its author type.
    fn node(
        &self,
        id: usize,
        node: &Node,
        imported: &[Ident; 3],
        facade: &Ident,
    ) -> (usize, TokenStream) {
        let ident = &node.ident;
        let depth = self.modules[node.scope].len();
        let root = crate::supers(depth);
        let bindings = crate::import_module(depth, imported);
        let mirror = self.schema.mirror(id);
        let payloads = node.owner.as_ref().map_or_else(
            || bindings.clone(),
            |owner| {
                let [ns, package, _] = imported;
                let interface = crate::rust_ident(owner);
                quote! { #root #ns::#package::#interface }
            },
        );
        let method = &self.method;
        let decode = &self.decode;
        let encoded = self.encode_node(id, node, (&bindings, &payloads), &mirror);
        let decoded = self.decode_node(node, &bindings, &mirror);
        let root_wrappers = (id == 0).then(|| {
            quote! {
                /// Encode this state as a finite, normalized guest mirror.
                pub(crate) fn __tembra_state_to_mirror(
                    &self,
                ) -> ::core::result::Result<#bindings::#mirror, #root __tembra_state::String> {
                    self.#method()
                }

                /// Reconstruct the author state from an authoritative guest mirror.
                pub(crate) fn __tembra_state_from_mirror(value: #bindings::#mirror) -> Self {
                    Self::#decode(value)
                }
            }
        });

        let code = quote! {
            ::#facade::__guest! {
                impl #ident {
                    /// Encode this value through the state's structural WIT fields.
                    pub(crate) fn #method(
                        &self,
                    ) -> ::core::result::Result<#bindings::#mirror, #root __tembra_state::String> {
                        extern crate alloc;
                        #encoded
                    }

                    /// Reconstruct the author value from its typed guest mirror.
                    pub(crate) fn #decode(value: #bindings::#mirror) -> Self {
                        extern crate alloc;
                        #decoded
                    }

                    #root_wrappers
                }
            }
        };
        (node.scope, code)
    }
}

//! Convert named records and enum cases at their declaring scopes.
use super::Conversion;
use crate::typed_state::{Case, NodeKind};
use crate::wit;
use heck::ToUpperCamelCase;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Ident;

impl Conversion<'_> {
    /// Encode a named definition without cloning its author value.
    pub(super) fn encode_node(
        &self,
        kind: &NodeKind,
        scope: usize,
        bindings: &TokenStream,
        mirror: &Ident,
    ) -> TokenStream {
        match kind {
            NodeKind::Record(fields) => {
                let fields = fields.iter().map(|field| {
                    let ident = &field.ident;
                    let key = crate::rust_ident(&wit::kebab(ident));
                    let value = self.subtree(&field.ty, quote! { &self.#ident }, true, scope);
                    quote! { #key: #value? }
                });
                quote! {
                    ::core::result::Result::Ok(#bindings::#mirror {
                        #(#fields,)*
                    })
                }
            }
            NodeKind::Enum(cases) => {
                let arms = cases.iter().map(|(case, payload)| {
                    let mirror_case = format_ident!("{}", wit::kebab(case).to_upper_camel_case());
                    match payload {
                        Case::None => quote! {
                            Self::#case => ::core::result::Result::Ok(
                                #bindings::#mirror::#mirror_case,
                            )
                        },
                        Case::Value(ty) => {
                            let value = self.subtree(ty, quote! { item }, true, scope);
                            quote! {
                                Self::#case(item) => ::core::result::Result::Ok(
                                    #bindings::#mirror::#mirror_case(#value?),
                                )
                            }
                        }
                        Case::Fields(fields) => {
                            let names = fields.iter().map(|field| &field.ident);
                            let named = format_ident!(
                                "{}{}",
                                mirror,
                                wit::kebab(case).to_upper_camel_case(),
                            );
                            let values = fields.iter().map(|field| {
                                let ident = &field.ident;
                                let key = crate::rust_ident(&wit::kebab(ident));
                                let value = self.subtree(&field.ty, quote! { #ident }, true, scope);
                                quote! { #key: #value? }
                            });
                            quote! {
                                Self::#case { #(#names,)* } => ::core::result::Result::Ok(
                                    #bindings::#mirror::#mirror_case(#bindings::#named {
                                        #(#values,)*
                                    }),
                                )
                            }
                        }
                    }
                });
                quote! {
                    match self {
                        #(#arms,)*
                    }
                }
            }
        }
    }

    /// Reconstruct a named definition by consuming its guest mirror.
    pub(super) fn decode_node(
        &self,
        kind: &NodeKind,
        scope: usize,
        bindings: &TokenStream,
        mirror: &Ident,
    ) -> TokenStream {
        match kind {
            NodeKind::Record(fields) => {
                let fields = fields.iter().map(|field| {
                    let ident = &field.ident;
                    let key = crate::rust_ident(&wit::kebab(ident));
                    let value = self.subtree(&field.ty, quote! { value.#key }, false, scope);
                    quote! { #ident: #value }
                });
                quote! {
                    Self {
                        #(#fields,)*
                    }
                }
            }
            NodeKind::Enum(cases) => {
                let arms = cases.iter().map(|(case, payload)| {
                    let mirror_case = format_ident!("{}", wit::kebab(case).to_upper_camel_case());
                    match payload {
                        Case::None => quote! { #bindings::#mirror::#mirror_case => Self::#case },
                        Case::Value(ty) => {
                            let value = self.subtree(ty, quote! { item }, false, scope);
                            quote! { #bindings::#mirror::#mirror_case(item) => Self::#case(#value) }
                        }
                        Case::Fields(fields) => {
                            let values = fields.iter().map(|field| {
                                let ident = &field.ident;
                                let key = crate::rust_ident(&wit::kebab(ident));
                                let value =
                                    self.subtree(&field.ty, quote! { item.#key }, false, scope);
                                quote! { #ident: #value }
                            });
                            quote! {
                                #bindings::#mirror::#mirror_case(item) => Self::#case {
                                    #(#values,)*
                                }
                            }
                        }
                    }
                });
                quote! {
                    match value {
                        #(#arms,)*
                    }
                }
            }
        }
    }
}

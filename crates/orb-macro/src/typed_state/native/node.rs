//! Each state node receives an inherent structural codec beside its author type.
use super::Codec;
use crate::typed_state::{Case, NodeKind};
use crate::wit;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Ident;

/// Generate one record, enumeration or variant codec in its declaring scope.
pub(super) fn code(codec: &Codec<'_>, ident: &Ident, kind: &NodeKind, scope: usize) -> TokenStream {
    let facade = codec.facade;
    let (encode, decode) = match kind {
        NodeKind::Record(fields) => (
            codec.record_encode(fields, |field| quote! { &self.#field }, scope),
            codec.record_decode(fields, quote! { Self }, quote! { value }, scope),
        ),
        NodeKind::Enum(cases) if cases.iter().all(|(_, case)| matches!(case, Case::None)) => {
            let written = cases.iter().map(|(case, _)| {
                let tag = wit::kebab(case);
                quote! { Self::#case => #tag, }
            });
            let read = cases.iter().map(|(case, _)| {
                let tag = wit::kebab(case);
                quote! { #tag => ::core::result::Result::Ok(Self::#case), }
            });
            (
                quote! {
                    ::core::result::Result::Ok(::#facade::serde_json::Value::String(
                        ::std::string::String::from(match self { #(#written)* })
                    ))
                },
                quote! {
                    match value {
                        ::#facade::serde_json::Value::String(tag) => match tag.as_str() {
                            #(#read)*
                            _ => ::core::result::Result::Err(::std::format!(
                                "unknown state enum case `{}`", tag
                            )),
                        },
                        _ => ::core::result::Result::Err(::std::string::String::from(
                            "expected a state enum string"
                        )),
                    }
                },
            )
        }
        NodeKind::Enum(cases) => {
            let written = cases.iter().map(|(case, payload)| {
                let tag = wit::kebab(case);
                let (pattern, payload) = match payload {
                    Case::None => (quote! { Self::#case }, None),
                    Case::Value(ty) => (
                        quote! { Self::#case(item) },
                        Some(codec.encode(ty, quote! { item }, scope)),
                    ),
                    Case::Fields(fields) => {
                        let names: Vec<_> = fields
                            .iter()
                            .enumerate()
                            .map(|(index, field)| {
                                (&field.ident, format_ident!("__tembra_state_field_{index}"))
                            })
                            .collect();
                        let patterns = names.iter().map(|(field, name)| quote! { #field: #name });
                        (
                            quote! { Self::#case { #(#patterns),* } },
                            Some(codec.record_encode(
                                fields,
                                |field| {
                                    let (_, name) = names
                                        .iter()
                                        .find(|(ident, _)| *ident == field)
                                        .expect("state payload field");
                                    quote! { #name }
                                },
                                scope,
                            )),
                        )
                    }
                };
                let payload = payload.map(|value| {
                    quote! {
                        object.insert(::std::string::String::from("val"), #value?);
                    }
                });
                quote! {
                    #pattern => {
                        let mut object = ::#facade::serde_json::Map::new();
                        object.insert(
                            ::std::string::String::from("tag"),
                            ::#facade::serde_json::Value::String(::std::string::String::from(#tag))
                        );
                        #payload
                        ::core::result::Result::Ok(::#facade::serde_json::Value::Object(object))
                    },
                }
            });
            let read = cases.iter().map(|(case, payload)| {
                let tag = wit::kebab(case);
                match payload {
                    Case::None => quote! {
                        (#tag, ::core::option::Option::None) => ::core::result::Result::Ok(Self::#case),
                    },
                    Case::Value(ty) => {
                        let value = codec.decode(ty, quote! { item }, scope);
                        quote! {
                            (#tag, ::core::option::Option::Some(item)) => ::core::result::Result::Ok(Self::#case(#value?)),
                        }
                    }
                    Case::Fields(fields) => {
                        let value = codec.record_decode(
                            fields,
                            quote! { Self::#case },
                            quote! { item },
                            scope,
                        );
                        quote! { (#tag, ::core::option::Option::Some(item)) => #value, }
                    }
                }
            });
            (
                quote! {
                    match self {
                        #(#written)*
                    }
                },
                quote! {
                    match value {
                        ::#facade::serde_json::Value::Object(mut object) => {
                            let tag = object.remove("tag");
                            let payload = object.remove("val");
                            if !object.is_empty() {
                                return ::core::result::Result::Err(::std::string::String::from(
                                    "unexpected state variant field"
                                ));
                            }
                            match tag {
                                ::core::option::Option::Some(::#facade::serde_json::Value::String(tag)) => match (tag.as_str(), payload) {
                                    #(#read)*
                                    _ => ::core::result::Result::Err(::std::string::String::from(
                                        "unknown state case or invalid payload"
                                    )),
                                },
                                _ => ::core::result::Result::Err(::std::string::String::from(
                                    "expected a state variant tag"
                                )),
                            }
                        },
                        _ => ::core::result::Result::Err(::std::string::String::from(
                            "expected a state variant object"
                        )),
                    }
                },
            )
        }
    };
    let write_name = &codec.encode;
    let read_name = &codec.decode;
    let copy_name = &codec.duplicate;
    let (copy, normalize) = codec.node_copy(kind, scope);
    let normalize = normalize.map(|body| {
        let normalize_name = &codec.normalize;
        quote! {
            /// Refuse a non-finite float and store negative zero as zero, in place.
            pub(crate) fn #normalize_name(&mut self)
                -> ::core::result::Result<(), ::std::string::String>
            {
                #body
            }
        }
    });
    quote! {
        ::#facade::__host! {
            impl #ident {
                /// Copy this value field by field.
                pub(crate) fn #copy_name(&self) -> Self {
                    #copy
                }

                #normalize

                /// Encode this value with the structural state schema.
                pub(crate) fn #write_name(&self)
                    -> ::core::result::Result<::#facade::serde_json::Value, ::std::string::String>
                {
                    #encode
                }

                /// Decode the exact structural state shape.
                pub(crate) fn #read_name(value: ::#facade::serde_json::Value)
                    -> ::core::result::Result<Self, ::std::string::String>
                {
                    #decode
                }
            }
        }
    }
}

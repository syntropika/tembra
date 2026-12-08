//! Native JSON values decode according to the structural state schema.
use super::Codec;
use crate::typed_state::Ty;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

impl Codec<'_> {
    /// Decode a subtree with exact integer ranges and finite floats.
    pub(super) fn decode(&self, ty: &Ty, value: TokenStream, scope: usize) -> TokenStream {
        let facade = self.facade;
        match ty {
            Ty::Primitive(name) if matches!(name.as_str(), "f32" | "f64") => {
                let ty = format_ident!("{name}");
                quote! {
                    match #value {
                        ::#facade::serde_json::Value::Number(number) => match number.as_f64() {
                            ::core::option::Option::Some(number) if (number as #ty).is_finite() => {
                                let number = number as #ty;
                                ::core::result::Result::<_, ::std::string::String>::Ok(
                                    if number == 0.0 { 0.0 as #ty } else { number }
                                )
                            },
                            _ => ::core::result::Result::Err(::std::string::String::from(
                                "expected a finite state float"
                            )),
                        },
                        _ => ::core::result::Result::Err(::std::string::String::from(
                            "expected a state number"
                        )),
                    }
                }
            }
            Ty::Primitive(name) if name == "bool" => quote! {
                match #value {
                    ::#facade::serde_json::Value::Bool(value) => ::core::result::Result::<_, ::std::string::String>::Ok(value),
                    _ => ::core::result::Result::Err(::std::string::String::from(
                        "expected a state boolean"
                    )),
                }
            },
            Ty::Primitive(name) if name == "char" => quote! {
                match #value {
                    ::#facade::serde_json::Value::String(value) => {
                        let mut chars = value.chars();
                        match (chars.next(), chars.next()) {
                            (::core::option::Option::Some(value), ::core::option::Option::None) => ::core::result::Result::<_, ::std::string::String>::Ok(value),
                            _ => ::core::result::Result::Err(::std::string::String::from(
                                "expected one state character"
                            )),
                        }
                    },
                    _ => ::core::result::Result::Err(::std::string::String::from(
                        "expected a state character string"
                    )),
                }
            },
            Ty::Primitive(name) => {
                let ty = format_ident!("{name}");
                let accessor = if name.starts_with('u') {
                    format_ident!("as_u64")
                } else {
                    format_ident!("as_i64")
                };
                quote! {
                    match #value {
                        ::#facade::serde_json::Value::Number(number) => number.#accessor()
                            .and_then(|value| <#ty as ::core::convert::TryFrom<_>>::try_from(value).ok())
                            .ok_or_else(|| ::std::string::String::from(
                                "state integer is outside its WIT range"
                            )),
                        _ => ::core::result::Result::Err(::std::string::String::from(
                            "expected an exact state integer"
                        )),
                    }
                }
            }
            Ty::String => quote! {
                match #value {
                    ::#facade::serde_json::Value::String(value) => ::core::result::Result::<_, ::std::string::String>::Ok(value),
                    _ => ::core::result::Result::Err(::std::string::String::from(
                        "expected a state string"
                    )),
                }
            },
            Ty::Consumed(index) => {
                let depth = self.modules[scope].len();
                let ty = self.schema.consumed_path(*index, depth);
                let root = crate::supers(depth);
                let boundary = format_ident!("{}", crate::native::BOUNDARY);
                quote! { <#ty as #root #boundary>::decode(#value) }
            }
            Ty::Named(id) => {
                let node = &self.schema.nodes[*id];
                let ty = crate::relative(
                    self.modules[scope].len(),
                    &self.modules[node.scope],
                    &node.ident,
                );
                let decode = &self.decode;
                quote! { #ty::#decode(#value) }
            }
            Ty::Option(inner) => {
                let item = self.decode(inner, quote! { item }, scope);
                quote! {
                    match #value {
                        ::#facade::serde_json::Value::Null => ::core::result::Result::<_, ::std::string::String>::Ok(
                            ::core::option::Option::None
                        ),
                        item => (#item).map(::core::option::Option::Some),
                    }
                }
            }
            Ty::List(inner) => {
                let item = self.decode(inner, quote! { item }, scope);
                quote! {
                    match #value {
                        ::#facade::serde_json::Value::Array(items) => items.into_iter()
                            .map(|item| #item)
                            .collect::<::core::result::Result<
                                ::std::vec::Vec<_>, ::std::string::String
                            >>(),
                        _ => ::core::result::Result::Err(::std::string::String::from(
                            "expected a state list"
                        )),
                    }
                }
            }
            Ty::Result(ok, err) => {
                let side = |inner: &Option<Box<Ty>>, tag: &str, variant: TokenStream| match inner {
                    Some(inner) => {
                        let item = self.decode(inner, quote! { item }, scope);
                        quote! {
                            (#tag, ::core::option::Option::Some(item)) => (#item).map(#variant),
                        }
                    }
                    None => {
                        quote! {
                            (#tag, ::core::option::Option::None) => ::core::result::Result::<_, ::std::string::String>::Ok(#variant(())),
                        }
                    }
                };
                let ok = side(ok, "ok", quote! { ::core::result::Result::Ok });
                let err = side(err, "err", quote! { ::core::result::Result::Err });
                quote! {
                    match #value {
                        ::#facade::serde_json::Value::Object(mut object) => {
                            let tag = object.remove("tag");
                            let payload = object.remove("val");
                            if !object.is_empty() {
                                return ::core::result::Result::Err(::std::string::String::from(
                                    "unexpected state result field"
                                ));
                            }
                            match tag {
                                ::core::option::Option::Some(::#facade::serde_json::Value::String(tag)) => match (tag.as_str(), payload) {
                                    #ok
                                    #err
                                    _ => ::core::result::Result::Err(::std::string::String::from(
                                        "unknown state result case or invalid payload"
                                    )),
                                },
                                _ => ::core::result::Result::Err(::std::string::String::from(
                                    "expected a state result tag"
                                )),
                            }
                        },
                        _ => ::core::result::Result::Err(::std::string::String::from(
                            "expected a state result object"
                        )),
                    }
                }
            }
            Ty::Tuple(items) => {
                let count = items.len();
                let names: Vec<_> = (0..count)
                    .map(|i| format_ident!("__tembra_tuple_{i}"))
                    .collect();
                let read = items
                    .iter()
                    .zip(&names)
                    .map(|(ty, name)| self.decode(ty, quote! { #name }, scope));
                quote! {
                    match #value {
                        ::#facade::serde_json::Value::Array(items) => {
                            let [#(#names),*] = <[::#facade::serde_json::Value; #count]>::try_from(items)
                                .map_err(|_| ::std::string::String::from(
                                    "state tuple has the wrong length"
                                ))?;
                            ::core::result::Result::<_, ::std::string::String>::Ok((#(#read?,)*))
                        },
                        _ => ::core::result::Result::Err(::std::string::String::from(
                            "expected a state tuple array"
                        )),
                    }
                }
            }
        }
    }
}

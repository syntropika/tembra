//! Native structural state codecs preserve WIT values without author serialization.
use crate::typed_state::{Case, Field, NodeKind, Schema, Ty};
use crate::{State, wit};
use heck::ToSnakeCase;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Ident;
use tembra_contracts::javascript_name;

/// Generate each codec beside the author's fields, where their visibility permits access.
pub(crate) fn code(
    schema: &Schema,
    state: &State,
    modules: &[Vec<Ident>],
    facade: &Ident,
) -> Vec<(usize, TokenStream)> {
    let codec = Codec {
        schema,
        modules,
        facade,
        encode: format_ident!("__tembra_{}_encode", schema.binding_name().to_snake_case()),
        decode: format_ident!("__tembra_{}_decode", schema.binding_name().to_snake_case()),
    };
    let mut output = Vec::new();
    for node in &schema.nodes {
        let ident = &node.ident;
        let (encode, decode) = match &node.kind {
            NodeKind::Record(fields) => (
                codec.record_encode(fields, |field| quote! { &self.#field }),
                codec.record_decode(fields, quote! { Self }, quote! { value }, node.scope),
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
                    quote! { ::core::result::Result::Ok(::#facade::serde_json::Value::String(
                        ::std::string::String::from(match self { #(#written)* })
                    )) },
                    quote! { match value {
                        ::#facade::serde_json::Value::String(tag) => match tag.as_str() {
                            #(#read)*
                            _ => ::core::result::Result::Err(::std::format!("unknown state enum case `{}`", tag)),
                        },
                        _ => ::core::result::Result::Err(::std::string::String::from("expected a state enum string")),
                    } },
                )
            }
            NodeKind::Enum(cases) => {
                let written = cases.iter().map(|(case, payload)| {
                    let tag = wit::kebab(case);
                    let (pattern, payload) = match payload {
                        Case::None => (quote! { Self::#case }, None),
                        Case::Value(ty) => (
                            quote! { Self::#case(item) },
                            Some(codec.encode(ty, quote! { item })),
                        ),
                        Case::Fields(fields) => {
                            let names: Vec<_> = fields.iter().enumerate().map(|(index, field)| {
                                (&field.ident, format_ident!("__tembra_state_field_{index}"))
                            }).collect();
                            let patterns = names.iter().map(|(field, name)| quote! { #field: #name });
                            (
                                quote! { Self::#case { #(#patterns),* } },
                                Some(codec.record_encode(fields, |field| {
                                    let (_, name) = names.iter().find(|(ident, _)| *ident == field).expect("state payload field");
                                    quote! { #name }
                                })),
                            )
                        }
                    };
                    let payload = payload.map(|value| quote! {
                        object.insert(::std::string::String::from("val"), #value?);
                    });
                    quote! { #pattern => {
                        let mut object = ::#facade::serde_json::Map::new();
                        object.insert(::std::string::String::from("tag"), ::#facade::serde_json::Value::String(::std::string::String::from(#tag)));
                        #payload
                        ::core::result::Result::Ok(::#facade::serde_json::Value::Object(object))
                    }, }
                });
                let read = cases.iter().map(|(case, payload)| {
                    let tag = wit::kebab(case);
                    match payload {
                        Case::None => quote! { (#tag, ::core::option::Option::None) => ::core::result::Result::Ok(Self::#case), },
                        Case::Value(ty) => {
                            let value = codec.decode(ty, quote! { item }, node.scope);
                            quote! { (#tag, ::core::option::Option::Some(item)) => ::core::result::Result::Ok(Self::#case(#value?)), }
                        }
                        Case::Fields(fields) => {
                            let value = codec.record_decode(fields, quote! { Self::#case }, quote! { item }, node.scope);
                            quote! { (#tag, ::core::option::Option::Some(item)) => #value, }
                        }
                    }
                });
                (
                    quote! { match self { #(#written)* } },
                    quote! { match value {
                        ::#facade::serde_json::Value::Object(mut object) => {
                            let tag = object.remove("tag");
                            let payload = object.remove("val");
                            if !object.is_empty() {
                                return ::core::result::Result::Err(::std::string::String::from("unexpected state variant field"));
                            }
                            match tag {
                                ::core::option::Option::Some(::#facade::serde_json::Value::String(tag)) => match (tag.as_str(), payload) {
                                    #(#read)*
                                    _ => ::core::result::Result::Err(::std::string::String::from("unknown state case or invalid payload")),
                                },
                                _ => ::core::result::Result::Err(::std::string::String::from("expected a state variant tag")),
                            }
                        },
                        _ => ::core::result::Result::Err(::std::string::String::from("expected a state variant object")),
                    } },
                )
            }
        };
        let write_name = &codec.encode;
        let read_name = &codec.decode;
        output.push((node.scope, quote! { ::#facade::__host! {
            impl #ident {
                /// Encode this value with the structural state schema.
                pub(crate) fn #write_name(&self) -> ::core::result::Result<::#facade::serde_json::Value, ::std::string::String> { #encode }

                /// Decode the exact structural state shape.
                pub(crate) fn #read_name(value: ::#facade::serde_json::Value) -> ::core::result::Result<Self, ::std::string::String> { #decode }
            }
        } }));
    }
    let ident = &state.ident;
    let root = crate::supers(modules[state.scope].len());
    let encode = &codec.encode;
    let decode = &codec.decode;
    let validate = state.validator.as_ref().map_or_else(
        || quote! { ::core::result::Result::Ok(()) },
        |validator| quote! { self.#validator() },
    );
    let validate_value = if state.validator.is_some() {
        quote! {Self::#decode(value.clone()).and_then(|state| <Self as #root __tembra_state::NativeState>::validate(&state))}
    } else {
        quote! {let _=value;::core::result::Result::Ok(())}
    };
    output.push((state.scope, quote! { ::#facade::__host! {
        impl #root __tembra_state::NativeState for #ident {
            fn encode(&self) -> ::core::result::Result<::#facade::serde_json::Value, ::std::string::String> { self.#encode() }
            fn decode(value: ::#facade::serde_json::Value) -> ::core::result::Result<Self, ::std::string::String> { Self::#decode(value) }
            fn validate(&self) -> ::core::result::Result<(), ::std::string::String> { #validate }
            fn validate_value(value: &::#facade::serde_json::Value) -> ::core::result::Result<(), ::std::string::String> { #validate_value }
        }
    } }));
    output
}

/// State-specific helper names avoid collisions when multiple states share an author type.
struct Codec<'a> {
    schema: &'a Schema,
    modules: &'a [Vec<Ident>],
    facade: &'a Ident,
    encode: Ident,
    decode: Ident,
}

impl Codec<'_> {
    /// Encode a record from borrowed author fields.
    fn record_encode(
        &self,
        fields: &[Field],
        value: impl Fn(&Ident) -> TokenStream,
    ) -> TokenStream {
        let facade = self.facade;
        let members = fields.iter().map(|field| {
            let key = javascript_name(&wit::kebab(&field.ident));
            let written = self.encode(&field.ty, value(&field.ident));
            quote! { object.insert(::std::string::String::from(#key), #written?); }
        });
        quote! { {
            let mut object = ::#facade::serde_json::Map::new();
            #(#members)*
            ::core::result::Result::<_, ::std::string::String>::Ok(::#facade::serde_json::Value::Object(object))
        } }
    }

    /// Decode exactly the fields of a record or a named variant payload.
    fn record_decode(
        &self,
        fields: &[Field],
        built: TokenStream,
        value: TokenStream,
        scope: usize,
    ) -> TokenStream {
        let facade = self.facade;
        let members = fields.iter().map(|field| {
            let ident = &field.ident;
            let key = javascript_name(&wit::kebab(ident));
            let read = self.decode(&field.ty, quote! { item }, scope);
            quote! { #ident: {
                let item = object.remove(#key).ok_or_else(|| ::std::format!("missing state field `{}`", #key))?;
                #read?
            }, }
        });
        quote! { match #value {
            ::#facade::serde_json::Value::Object(mut object) => {
                let value = #built { #(#members)* };
                if object.is_empty() { ::core::result::Result::<_, ::std::string::String>::Ok(value) }
                else { ::core::result::Result::Err(::std::string::String::from("unexpected state record field")) }
            },
            _ => ::core::result::Result::Err(::std::string::String::from("expected a state record object")),
        } }
    }

    /// Encode one borrowed subtree without requiring author Clone or Serde.
    fn encode(&self, ty: &Ty, value: TokenStream) -> TokenStream {
        let facade = self.facade;
        match ty {
            Ty::Primitive(name) if matches!(name.as_str(), "f32" | "f64") => quote! { {
                let number = f64::from(*#value);
                let number = if number == 0.0 { 0.0 } else { number };
                ::#facade::serde_json::Number::from_f64(number)
                    .map(::#facade::serde_json::Value::Number)
                    .ok_or_else(|| ::std::string::String::from("typed state cannot store NaN or infinite floats"))
            } },
            Ty::Primitive(name) if name == "char" => {
                quote! { ::core::result::Result::<_, ::std::string::String>::Ok(::#facade::serde_json::Value::String((#value).to_string())) }
            }
            Ty::Primitive(_) => {
                quote! { ::core::result::Result::<_, ::std::string::String>::Ok(::#facade::serde_json::Value::from(*#value)) }
            }
            Ty::String => {
                quote! { ::core::result::Result::<_, ::std::string::String>::Ok(::#facade::serde_json::Value::String(::std::string::String::from((#value).as_str()))) }
            }
            Ty::Named(_) => {
                let encode = &self.encode;
                quote! { (#value).#encode() }
            }
            Ty::Option(inner) => {
                let item = self.encode(inner, quote! { item });
                quote! { match #value {
                    ::core::option::Option::Some(item) => #item,
                    ::core::option::Option::None => ::core::result::Result::<_, ::std::string::String>::Ok(::#facade::serde_json::Value::Null),
                } }
            }
            Ty::List(inner) => {
                let item = self.encode(inner, quote! { item });
                quote! {
                    (#value).iter().map(|item| #item).collect::<::core::result::Result<::std::vec::Vec<_>, ::std::string::String>>().map(::#facade::serde_json::Value::Array)
                }
            }
            Ty::Result(ok, err) => {
                let side = |inner: &Option<Box<Ty>>, tag: &str, variant: TokenStream| {
                    let payload = inner.as_ref().map(|inner| {
                        let item = self.encode(inner, quote! { item });
                        quote! { object.insert(::std::string::String::from("val"), #item?); }
                    });
                    let pattern = if inner.is_some() {
                        quote! { #variant(item) }
                    } else {
                        quote! { #variant(_) }
                    };
                    quote! { #pattern => {
                        let mut object = ::#facade::serde_json::Map::new();
                        object.insert(::std::string::String::from("tag"), ::#facade::serde_json::Value::String(::std::string::String::from(#tag)));
                        #payload
                        ::core::result::Result::<_, ::std::string::String>::Ok(::#facade::serde_json::Value::Object(object))
                    }, }
                };
                let ok = side(ok, "ok", quote! { ::core::result::Result::Ok });
                let err = side(err, "err", quote! { ::core::result::Result::Err });
                quote! { match #value { #ok #err } }
            }
            Ty::Tuple(items) => {
                let items = items.iter().enumerate().map(|(index, ty)| {
                    let index = syn::Index::from(index);
                    self.encode(ty, quote! { &(#value).#index })
                });
                quote! { ::core::result::Result::<_, ::std::string::String>::Ok(::#facade::serde_json::Value::Array(::std::vec![#(#items?),*])) }
            }
        }
    }

    /// Decode a subtree with exact integer ranges and finite floats.
    fn decode(&self, ty: &Ty, value: TokenStream, scope: usize) -> TokenStream {
        let facade = self.facade;
        match ty {
            Ty::Primitive(name) if matches!(name.as_str(), "f32" | "f64") => {
                let ty = format_ident!("{name}");
                quote! { match #value {
                    ::#facade::serde_json::Value::Number(number) => match number.as_f64() {
                        ::core::option::Option::Some(number) if (number as #ty).is_finite() => {
                            let number = number as #ty;
                            ::core::result::Result::<_, ::std::string::String>::Ok(if number == 0.0 { 0.0 as #ty } else { number })
                        },
                        _ => ::core::result::Result::Err(::std::string::String::from("expected a finite state float")),
                    },
                    _ => ::core::result::Result::Err(::std::string::String::from("expected a state number")),
                } }
            }
            Ty::Primitive(name) if name == "bool" => quote! { match #value {
                ::#facade::serde_json::Value::Bool(value) => ::core::result::Result::<_, ::std::string::String>::Ok(value),
                _ => ::core::result::Result::Err(::std::string::String::from("expected a state boolean")),
            } },
            Ty::Primitive(name) if name == "char" => quote! { match #value {
                ::#facade::serde_json::Value::String(value) => {
                    let mut chars = value.chars();
                    match (chars.next(), chars.next()) {
                        (::core::option::Option::Some(value), ::core::option::Option::None) => ::core::result::Result::<_, ::std::string::String>::Ok(value),
                        _ => ::core::result::Result::Err(::std::string::String::from("expected one state character")),
                    }
                },
                _ => ::core::result::Result::Err(::std::string::String::from("expected a state character string")),
            } },
            Ty::Primitive(name) => {
                let ty = format_ident!("{name}");
                let accessor = if name.starts_with('u') {
                    format_ident!("as_u64")
                } else {
                    format_ident!("as_i64")
                };
                quote! { match #value {
                    ::#facade::serde_json::Value::Number(number) => number.#accessor()
                        .and_then(|value| <#ty as ::core::convert::TryFrom<_>>::try_from(value).ok())
                        .ok_or_else(|| ::std::string::String::from("state integer is outside its WIT range")),
                    _ => ::core::result::Result::Err(::std::string::String::from("expected an exact state integer")),
                } }
            }
            Ty::String => quote! { match #value {
                ::#facade::serde_json::Value::String(value) => ::core::result::Result::<_, ::std::string::String>::Ok(value),
                _ => ::core::result::Result::Err(::std::string::String::from("expected a state string")),
            } },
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
                quote! { match #value {
                    ::#facade::serde_json::Value::Null => ::core::result::Result::<_, ::std::string::String>::Ok(::core::option::Option::None),
                    item => (#item).map(::core::option::Option::Some),
                } }
            }
            Ty::List(inner) => {
                let item = self.decode(inner, quote! { item }, scope);
                quote! { match #value {
                    ::#facade::serde_json::Value::Array(items) => items.into_iter().map(|item| #item).collect::<::core::result::Result<::std::vec::Vec<_>, ::std::string::String>>(),
                    _ => ::core::result::Result::Err(::std::string::String::from("expected a state list")),
                } }
            }
            Ty::Result(ok, err) => {
                let side = |inner: &Option<Box<Ty>>, tag: &str, variant: TokenStream| match inner {
                    Some(inner) => {
                        let item = self.decode(inner, quote! { item }, scope);
                        quote! { (#tag, ::core::option::Option::Some(item)) => (#item).map(#variant), }
                    }
                    None => {
                        quote! { (#tag, ::core::option::Option::None) => ::core::result::Result::<_, ::std::string::String>::Ok(#variant(())), }
                    }
                };
                let ok = side(ok, "ok", quote! { ::core::result::Result::Ok });
                let err = side(err, "err", quote! { ::core::result::Result::Err });
                quote! { match #value {
                    ::#facade::serde_json::Value::Object(mut object) => {
                        let tag = object.remove("tag");
                        let payload = object.remove("val");
                        if !object.is_empty() {
                            return ::core::result::Result::Err(::std::string::String::from("unexpected state result field"));
                        }
                        match tag {
                            ::core::option::Option::Some(::#facade::serde_json::Value::String(tag)) => match (tag.as_str(), payload) {
                                #ok #err
                                _ => ::core::result::Result::Err(::std::string::String::from("unknown state result case or invalid payload")),
                            },
                            _ => ::core::result::Result::Err(::std::string::String::from("expected a state result tag")),
                        }
                    },
                    _ => ::core::result::Result::Err(::std::string::String::from("expected a state result object")),
                } }
            }
            Ty::Tuple(items) => {
                let count = items.len();
                let names: Vec<_> = (0..count)
                    .map(|i| format_ident!("__tembra_tuple_{i}"))
                    .collect();
                let read = items
                    .iter()
                    .zip(&names)
                    .map(|(ty, name)| self.decode(ty, quote! {#name}, scope));
                quote! { match #value {
                    ::#facade::serde_json::Value::Array(items) => {
                        let [#(#names),*] = <[::#facade::serde_json::Value; #count]>::try_from(items)
                            .map_err(|_| ::std::string::String::from("state tuple has the wrong length"))?;
                        ::core::result::Result::<_, ::std::string::String>::Ok((#(#read?,)*))
                    },
                    _ => ::core::result::Result::Err(::std::string::String::from("expected a state tuple array")),
                } }
            }
        }
    }
}

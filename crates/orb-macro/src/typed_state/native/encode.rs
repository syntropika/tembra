//! Borrowed state values become exact native JSON values without author serialization.
use super::Codec;
use crate::typed_state::Ty;
use proc_macro2::TokenStream;
use quote::quote;

impl Codec<'_> {
    /// Encode one borrowed subtree without requiring author Clone or Serde.
    pub(super) fn encode(&self, ty: &Ty, value: TokenStream, scope: usize) -> TokenStream {
        let facade = self.facade;
        match ty {
            Ty::Primitive(name) if matches!(name.as_str(), "f32" | "f64") => quote! {
                {
                    let number = f64::from(*#value);
                    let number = if number == 0.0 { 0.0 } else { number };
                    ::#facade::serde_json::Number::from_f64(number)
                        .map(::#facade::serde_json::Value::Number)
                        .ok_or_else(|| ::std::string::String::from(
                            "typed state cannot store NaN or infinite floats"
                        ))
                }
            },
            Ty::Primitive(name) if name == "char" => {
                quote! {
                    ::core::result::Result::<_, ::std::string::String>::Ok(
                        ::#facade::serde_json::Value::String((#value).to_string())
                    )
                }
            }
            Ty::Primitive(_) => {
                quote! {
                    ::core::result::Result::<_, ::std::string::String>::Ok(
                        ::#facade::serde_json::Value::from(*#value)
                    )
                }
            }
            Ty::String => {
                quote! {
                    ::core::result::Result::<_, ::std::string::String>::Ok(
                        ::#facade::serde_json::Value::String(
                            ::std::string::String::from((#value).as_str())
                        )
                    )
                }
            }
            Ty::Named(_) => {
                let encode = &self.encode;
                quote! { (#value).#encode() }
            }
            Ty::Consumed(index) => {
                let depth = self.modules[scope].len();
                let ty = self.schema.consumed_path(*index, depth);
                let root = crate::supers(depth);
                let boundary = quote::format_ident!("{}", crate::native::BOUNDARY);
                quote! {
                    <#ty as #root #boundary>::encode(::core::clone::Clone::clone(#value))
                }
            }
            Ty::Option(inner) => {
                let item = self.encode(inner, quote! { item }, scope);
                quote! {
                    match #value {
                        ::core::option::Option::Some(item) => #item,
                        ::core::option::Option::None => ::core::result::Result::<_, ::std::string::String>::Ok(
                            ::#facade::serde_json::Value::Null
                        ),
                    }
                }
            }
            Ty::List(inner) => {
                let item = self.encode(inner, quote! { item }, scope);
                quote! {
                    (#value).iter()
                        .map(|item| #item)
                        .collect::<::core::result::Result<
                            ::std::vec::Vec<_>, ::std::string::String
                        >>()
                        .map(::#facade::serde_json::Value::Array)
                }
            }
            Ty::Result(ok, err) => {
                let side = |inner: &Option<Box<Ty>>, tag: &str, variant: TokenStream| {
                    let payload = inner.as_ref().map(|inner| {
                        let item = self.encode(inner, quote! { item }, scope);
                        quote! {
                            object.insert(::std::string::String::from("val"), #item?);
                        }
                    });
                    let pattern = if inner.is_some() {
                        quote! { #variant(item) }
                    } else {
                        quote! { #variant(_) }
                    };
                    quote! {
                        #pattern => {
                            let mut object = ::#facade::serde_json::Map::new();
                            object.insert(
                                ::std::string::String::from("tag"),
                                ::#facade::serde_json::Value::String(
                                    ::std::string::String::from(#tag)
                                )
                            );
                            #payload
                            ::core::result::Result::<_, ::std::string::String>::Ok(
                                ::#facade::serde_json::Value::Object(object)
                            )
                        },
                    }
                };
                let ok = side(ok, "ok", quote! { ::core::result::Result::Ok });
                let err = side(err, "err", quote! { ::core::result::Result::Err });
                quote! {
                    match #value {
                        #ok
                        #err
                    }
                }
            }
            Ty::Tuple(items) => {
                let items = items.iter().enumerate().map(|(index, ty)| {
                    let index = syn::Index::from(index);
                    self.encode(ty, quote! { &(#value).#index }, scope)
                });
                quote! {
                    ::core::result::Result::<_, ::std::string::String>::Ok(
                        ::#facade::serde_json::Value::Array(::std::vec![#(#items?),*])
                    )
                }
            }
        }
    }
}

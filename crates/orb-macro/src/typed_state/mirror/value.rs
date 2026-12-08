//! Convert portable subtrees and normalize floating-point values before storage.
use super::Conversion;
use crate::typed_state::Ty;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

impl Conversion<'_> {
    /// Encode a borrowed subtree or reconstruct one by consuming its mirror.
    pub(super) fn subtree(
        &self,
        ty: &Ty,
        value: TokenStream,
        encode: bool,
        scope: usize,
    ) -> TokenStream {
        match ty {
            Ty::Named(id) => {
                let node = &self.schema.nodes[*id];
                let root = crate::supers(self.modules[scope].len());
                let author = crate::from_root(&self.modules[node.scope], &node.ident);
                let method = &self.method;
                let decode = &self.decode;
                if encode {
                    quote! { (#value).#method() }
                } else {
                    quote! { #root #author::#decode(#value) }
                }
            }
            Ty::Primitive(name) if encode && matches!(name.as_str(), "f32" | "f64") => {
                quote! {{
                    let value = *(#value);
                    if !value.is_finite() {
                        ::core::result::Result::Err(alloc::string::String::from(
                            "typed state cannot store NaN or infinite floats",
                        ))
                    } else {
                        ::core::result::Result::Ok(if value == 0.0 {
                            0.0
                        } else {
                            value
                        })
                    }
                }}
            }
            Ty::Primitive(_) => {
                if encode {
                    quote! { ::core::result::Result::Ok::<_, alloc::string::String>(*(#value)) }
                } else {
                    value
                }
            }
            Ty::Consumed(index) if encode && self.schema.consumed[*index].normalize.is_some() => {
                let root = crate::supers(self.modules[scope].len());
                let normalize = self.schema.consumed_normalizer(*index);
                quote! {{
                    let mut value = ::core::clone::Clone::clone(#value);
                    #root #normalize(&mut value)?;
                    ::core::result::Result::Ok::<_, alloc::string::String>(value)
                }}
            }
            Ty::String | Ty::Consumed(_) => {
                if encode {
                    quote! { ::core::result::Result::Ok::<_, alloc::string::String>((#value).clone()) }
                } else {
                    value
                }
            }
            Ty::List(inner) => {
                let converted = self.subtree(inner, quote! { item }, encode, scope);
                if encode {
                    quote! {
                        (#value).iter().map(|item| #converted).collect::<
                            ::core::result::Result<alloc::vec::Vec<_>, alloc::string::String>,
                        >()
                    }
                } else {
                    quote! { (#value).into_iter().map(|item| #converted).collect() }
                }
            }
            Ty::Option(inner) => {
                let converted = self.subtree(inner, quote! { item }, encode, scope);
                if encode {
                    quote! { (#value).as_ref().map(|item| #converted).transpose() }
                } else {
                    quote! { (#value).map(|item| #converted) }
                }
            }
            Ty::Result(ok, err) => {
                let arms = [(ok, "Ok"), (err, "Err")].into_iter().map(|(side, tag)| {
                    let case = format_ident!("{tag}");
                    let wrap = quote! { ::core::result::Result::#case };
                    match side {
                        Some(ty) => {
                            let item = self.subtree(ty, quote! { item }, encode, scope);
                            if encode {
                                quote! {
                                    #wrap(item) => ::core::result::Result::Ok(#wrap(#item?))
                                }
                            } else {
                                quote! { #wrap(item) => #wrap(#item) }
                            }
                        }
                        None => {
                            if encode {
                                quote! {
                                    #wrap(()) => ::core::result::Result::Ok::<_, alloc::string::String>(
                                        #wrap(()),
                                    )
                                }
                            } else {
                                quote! { #wrap(()) => #wrap(()) }
                            }
                        }
                    }
                });
                quote! {
                    match #value {
                        #(#arms,)*
                    }
                }
            }
            Ty::Tuple(types) => {
                let fields = types.iter().enumerate().map(|(index, ty)| {
                    let index = syn::Index::from(index);
                    let item = if encode {
                        quote! { &(#value).#index }
                    } else {
                        quote! { (#value).#index }
                    };
                    let converted = self.subtree(ty, item, encode, scope);
                    if encode {
                        quote! { #converted? }
                    } else {
                        converted
                    }
                });
                if encode {
                    quote! { ::core::result::Result::Ok::<_, alloc::string::String>((#(#fields,)*)) }
                } else {
                    quote! { (#(#fields,)*) }
                }
            }
        }
    }
}

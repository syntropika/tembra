//! State values are copied and normalized field by field, without author Clone.
use super::Codec;
use crate::typed_state::{Case, NodeKind, Ty};
use proc_macro2::TokenStream;
use quote::quote;

impl Codec<'_> {
    /// Copy one borrowed subtree. `value` has type `&T`.
    pub(super) fn duplicate(&self, ty: &Ty, value: TokenStream) -> TokenStream {
        match ty {
            Ty::Primitive(_) => quote! { *#value },
            Ty::String | Ty::Consumed(_) => quote! { ::core::clone::Clone::clone(#value) },
            Ty::Named(_) => {
                let duplicate = &self.duplicate;
                quote! { (#value).#duplicate() }
            }
            Ty::Option(inner) => {
                let item = self.duplicate(inner, quote! { item });
                quote! { (#value).as_ref().map(|item| #item) }
            }
            Ty::List(inner) => {
                let item = self.duplicate(inner, quote! { item });
                quote! {
                    (#value).iter().map(|item| #item).collect::<::std::vec::Vec<_>>()
                }
            }
            Ty::Result(ok, err) => {
                let side = |inner: &Option<Box<Ty>>, variant: TokenStream| match inner {
                    Some(inner) => {
                        let item = self.duplicate(inner, quote! { item });
                        quote! { #variant(item) => #variant(#item), }
                    }
                    None => quote! { #variant(()) => #variant(()), },
                };
                let ok = side(ok, quote! { ::core::result::Result::Ok });
                let err = side(err, quote! { ::core::result::Result::Err });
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
                    self.duplicate(ty, quote! { &(#value).#index })
                });
                quote! { (#(#items,)*) }
            }
        }
    }

    /// Normalize one mutable subtree in place. `value` has type `&mut T`. The expression refuses
    /// a non-finite float and stores negative zero as zero.
    pub(super) fn normalize(&self, ty: &Ty, value: TokenStream, scope: usize) -> TokenStream {
        if !self.floats(ty) {
            return quote! { ::core::result::Result::<(), ::std::string::String>::Ok(()) };
        }
        match ty {
            Ty::Primitive(_) => quote! {
                {
                    let number = #value;
                    if !number.is_finite() {
                        ::core::result::Result::<(), ::std::string::String>::Err(
                            ::std::string::String::from(
                                "typed state cannot store NaN or infinite floats"
                            )
                        )
                    } else {
                        if *number == 0.0 {
                            *number = 0.0;
                        }
                        ::core::result::Result::Ok(())
                    }
                }
            },
            Ty::String => quote! { ::core::result::Result::<(), ::std::string::String>::Ok(()) },
            Ty::Consumed(index) => {
                let root = crate::supers(self.modules[scope].len());
                let normalize = self.schema.consumed_normalizer(*index);
                quote! { #root #normalize(#value) }
            }
            Ty::Named(_) => {
                let normalize = &self.normalize;
                quote! { (#value).#normalize() }
            }
            Ty::Option(inner) => {
                let item = self.normalize(inner, quote! { item }, scope);
                quote! {
                    match #value {
                        ::core::option::Option::Some(item) => #item,
                        ::core::option::Option::None => ::core::result::Result::Ok(()),
                    }
                }
            }
            Ty::List(inner) => {
                let item = self.normalize(inner, quote! { item }, scope);
                quote! { (#value).iter_mut().try_for_each(|item| #item) }
            }
            Ty::Result(ok, err) => {
                let side = |inner: &Option<Box<Ty>>, variant: TokenStream| match inner {
                    Some(inner) => {
                        let item = self.normalize(inner, quote! { item }, scope);
                        quote! { #variant(item) => #item, }
                    }
                    None => quote! { #variant(()) => ::core::result::Result::Ok(()), },
                };
                let ok = side(ok, quote! { ::core::result::Result::Ok });
                let err = side(err, quote! { ::core::result::Result::Err });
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
                    self.normalize(ty, quote! { &mut (#value).#index }, scope)
                });
                quote! {
                    {
                        #(#items?;)*
                        ::core::result::Result::<(), ::std::string::String>::Ok(())
                    }
                }
            }
        }
    }

    /// Whether a value of `ty` can hold a float, which normalization checks.
    pub(super) fn floats(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Primitive(name) => matches!(name.as_str(), "f32" | "f64"),
            Ty::String => false,
            Ty::Consumed(index) => self.schema.consumed[*index].normalize.is_some(),
            Ty::List(inner) | Ty::Option(inner) => self.floats(inner),
            Ty::Tuple(items) => items.iter().any(|item| self.floats(item)),
            Ty::Result(ok, err) => ok.iter().chain(err.iter()).any(|side| self.floats(side)),
            Ty::Named(id) => match &self.schema.nodes[*id].kind {
                NodeKind::Record(fields) => fields.iter().any(|field| self.floats(&field.ty)),
                NodeKind::Enum(cases) => cases.iter().any(|(_, case)| match case {
                    Case::None => false,
                    Case::Value(ty) => self.floats(ty),
                    Case::Fields(fields) => fields.iter().any(|field| self.floats(&field.ty)),
                }),
            },
        }
    }
}

impl Codec<'_> {
    /// The bodies of a node's copy and, when it holds a float, of its normalization, over `self`.
    pub(super) fn node_copy(
        &self,
        kind: &NodeKind,
        scope: usize,
    ) -> (TokenStream, Option<TokenStream>) {
        let floats = match kind {
            NodeKind::Record(fields) => fields.iter().any(|field| self.floats(&field.ty)),
            NodeKind::Enum(cases) => cases.iter().any(|(_, case)| match case {
                Case::None => false,
                Case::Value(ty) => self.floats(ty),
                Case::Fields(fields) => fields.iter().any(|field| self.floats(&field.ty)),
            }),
        };
        match kind {
            NodeKind::Record(fields) => {
                let copied = fields.iter().map(|field| {
                    let ident = &field.ident;
                    let value = self.duplicate(&field.ty, quote! { &self.#ident });
                    quote! { #ident: #value, }
                });
                let normalized = fields.iter().map(|field| {
                    let ident = &field.ident;
                    self.normalize(&field.ty, quote! { &mut self.#ident }, scope)
                });
                (
                    quote! { Self { #(#copied)* } },
                    floats.then(|| {
                        quote! {
                            #(#normalized?;)*
                            ::core::result::Result::Ok(())
                        }
                    }),
                )
            }
            NodeKind::Enum(cases) => {
                let copied = cases.iter().map(|(case, payload)| match payload {
                    Case::None => quote! { Self::#case => Self::#case, },
                    Case::Value(ty) => {
                        let value = self.duplicate(ty, quote! { item });
                        quote! { Self::#case(item) => Self::#case(#value), }
                    }
                    Case::Fields(fields) => {
                        let idents = fields.iter().map(|field| &field.ident);
                        let values = fields.iter().map(|field| {
                            let ident = &field.ident;
                            let value = self.duplicate(&field.ty, quote! { #ident });
                            quote! { #ident: #value }
                        });
                        quote! { Self::#case { #(#idents),* } => Self::#case { #(#values),* }, }
                    }
                });
                let normalized = cases.iter().map(|(case, payload)| match payload {
                    Case::None => quote! { Self::#case => ::core::result::Result::Ok(()), },
                    Case::Value(ty) => {
                        let value = self.normalize(ty, quote! { item }, scope);
                        quote! { Self::#case(item) => #value, }
                    }
                    Case::Fields(fields) => {
                        let idents = fields.iter().map(|field| &field.ident);
                        let values = fields.iter().map(|field| {
                            let ident = &field.ident;
                            self.normalize(&field.ty, quote! { #ident }, scope)
                        });
                        quote! {
                            Self::#case { #(#idents),* } => {
                                #(#values?;)*
                                ::core::result::Result::Ok(())
                            },
                        }
                    }
                });
                (
                    quote! { match self { #(#copied)* } },
                    floats.then(|| quote! { match self { #(#normalized)* } }),
                )
            }
        }
    }
}

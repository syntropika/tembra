//! Normalize floats in generated binding types without encoding or copying native values.
use proc_macro2::TokenStream;
use quote::quote;
use wit_parser::{Resolve, Type, TypeDefKind, TypeOwner};

/// Write the normalization of a mutable reference to a WIT value, if it reaches any floats.
pub(crate) fn normalize(resolve: &Resolve, ty: Type, value: TokenStream) -> Option<TokenStream> {
    let Type::Id(id) = ty else {
        return matches!(ty, Type::F32 | Type::F64).then(|| {
            quote! {
                let number = #value;
                if !number.is_finite() {
                    return ::core::result::Result::Err(alloc::string::String::from(
                        "typed state cannot store NaN or infinite floats",
                    ));
                }
                if *number == 0.0 {
                    *number = 0.0;
                }
            }
        });
    };
    let definition = &resolve.types[id];
    let child = |ty, value| normalize(resolve, ty, value);
    match &definition.kind {
        TypeDefKind::Type(inner) => child(*inner, value),
        TypeDefKind::Record(record) => sequence(record.fields.iter().filter_map(|field| {
            let name = crate::rust_ident(&field.name);
            child(field.ty, quote! { &mut (#value).#name })
        })),
        TypeDefKind::Tuple(tuple) => {
            sequence(tuple.types.iter().enumerate().filter_map(|(i, ty)| {
                let index = syn::Index::from(i);
                child(*ty, quote! { &mut (#value).#index })
            }))
        }
        TypeDefKind::List(inner) | TypeDefKind::FixedLengthList(inner, _) => {
            let body = child(*inner, quote! { item })?;
            Some(quote! { for item in #value { #body } })
        }
        TypeDefKind::Option(inner) => {
            let body = child(*inner, quote! { item })?;
            Some(quote! { if let ::core::option::Option::Some(item) = #value { #body } })
        }
        TypeDefKind::Result(result) => sequence(
            [
                (result.ok, quote! { ::core::result::Result::Ok }),
                (result.err, quote! { ::core::result::Result::Err }),
            ]
            .into_iter()
            .filter_map(|(side, case)| {
                let body = child(side?, quote! { item })?;
                Some(quote! { if let #case(item) = #value { #body } })
            }),
        ),
        TypeDefKind::Variant(variant) => {
            let TypeOwner::Interface(owner) = definition.owner else {
                return None;
            };
            let module = crate::import_module(0, &crate::hook_path(&resolve.id_of(owner)?));
            let ty = crate::type_ident(definition.name.as_deref()?);
            let mut cases = variant
                .cases
                .iter()
                .filter_map(|case| {
                    let body = child(case.ty?, quote! { item })?;
                    let name = crate::camel_ident(&case.name);
                    Some(quote! { #module::#ty::#name(item) => { #body } })
                })
                .peekable();
            cases.peek()?;
            Some(quote! {
                match #value {
                    #(#cases,)*
                    #[allow(unreachable_patterns)]
                    _ => {}
                }
            })
        }
        _ => None,
    }
}

/// Keep only nonempty sequences of statements.
fn sequence(statements: impl Iterator<Item = TokenStream>) -> Option<TokenStream> {
    let mut statements = statements.peekable();
    statements.peek()?;
    Some(quote! { #(#statements)* })
}

//! Revision-checked guest mirrors and typed root-field patches.
#[path = "typed_state/guest/cache.rs"]
mod cache;

use crate::{State, from_root, hook_path, import_module, supers, typed_state};
use heck::ToUpperCamelCase;
use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::{Ident, LitStr};

/// Generate one bounded guest cache and the state's scoped accessors.
pub(crate) fn code(
    state: &State,
    schema: &typed_state::Schema,
    package: &str,
    modules: &[Vec<Ident>],
    facade: &Ident,
) -> (TokenStream, TokenStream) {
    let cache = format_ident!("__tembra_{}", schema.binding_name().replace('-', "_"));
    let imported = hook_path(&schema.binding_identity(package));
    let [init_ns, init_package, init_interface] = hook_path(&schema.init_identity(package));
    let root_import = import_module(0, &imported);
    let [import_ns, import_package, import_interface] = &imported;
    let depth = modules[state.scope].len();
    let scope_import = import_module(depth, &imported);
    let root = supers(depth);
    let author = from_root(&modules[state.scope], &state.ident);
    let ident = &state.ident;
    let mirror = schema.root_mirror();
    let name = LitStr::new(&ident.to_string(), Span::call_site());
    let validate = state
        .validator
        .as_ref()
        .map(|validator| quote! { self.#validator()?; });
    let initial_validation = state.validator.as_ref().map(|_| {
        quote! {
            #author::__tembra_state_from_mirror(proposed.clone())
                .__tembra_state_guest_validate()
                .unwrap_or_else(|refusal| {
                    ::core::panic!("the `{}` initial state is invalid: {}", #name, refusal)
                });
        }
    });
    let update_validation = state.validator.as_ref().map(|_| {
        quote! {
            Self::__tembra_state_from_mirror(proposed.clone()).__tembra_state_guest_validate()?;
        }
    });
    let exported_validation = if state.validator.is_some() {
        quote! {
            #author::__tembra_state_from_mirror(value).__tembra_state_guest_validate()
        }
    } else {
        quote! {
            let _ = value;
            ::core::result::Result::Ok(())
        }
    };
    let patch_argument = if schema.patch_borrowed() {
        quote! { &patch }
    } else {
        quote! { patch }
    };
    let patches = schema.fields.iter().map(|field| {
        let ident = &field.ident;
        let spelling = crate::wit::kebab(ident);
        let field_name = crate::rust_ident(&spelling);
        let change = format_ident!("{}Change", spelling.to_upper_camel_case());
        if matches!(&field.ty, typed_state::Ty::List(_)) {
            let entry = format_ident!("{}Entry", spelling.to_upper_camel_case());
            quote! {
                #field_name: if base.value.#field_name == proposed.#field_name {
                    bindings::#change::Keep
                } else if base.value.#field_name.len() != proposed.#field_name.len() {
                    bindings::#change::Replace(proposed.#field_name.clone())
                } else {
                    let mut entries = alloc::vec::Vec::new();
                    let mut representable = true;
                    for (index, (before, after)) in base.value.#field_name.iter()
                        .zip(proposed.#field_name.iter()).enumerate()
                    {
                        if before != after {
                            match ::core::primitive::u32::try_from(index) {
                                ::core::result::Result::Ok(index) => {
                                    entries.push(bindings::#entry {
                                        index,
                                        value: after.clone(),
                                    });
                                    if entries.len() > proposed.#field_name.len() / 2 {
                                        representable = false;
                                        break;
                                    }
                                },
                                ::core::result::Result::Err(_) => {
                                    representable = false;
                                    break;
                                }
                            }
                        }
                    }
                    // Sparse edits copy only changed elements across the component boundary.
                    if representable && entries.len() <= proposed.#field_name.len() / 2 {
                        bindings::#change::Update(entries)
                    } else {
                        bindings::#change::Replace(proposed.#field_name.clone())
                    }
                },
            }
        } else {
            quote! {
                #field_name: if base.value.#field_name == proposed.#field_name {
                    bindings::#change::Keep
                } else {
                    bindings::#change::Set(proposed.#field_name.clone())
                },
            }
        }
    });
    let cache_runtime = cache::code(schema);
    let root_code = quote! {
        ::#facade::__guest! {
            #[doc(hidden)]
            pub(crate) mod #cache {
                use super::#import_ns::#import_package::#import_interface as bindings;
                use bindings::#mirror as Mirror;

                #cache_runtime
            }

            impl exports::#init_ns::#init_package::#init_interface::Guest for __TembraExports {
                /// Encode and validate the author's default as the initial state.
                fn initial() -> #root_import::#mirror {
                    let value = <#author as ::core::default::Default>::default();
                    let proposed = value.__tembra_state_to_mirror().unwrap_or_else(|refusal| {
                        ::core::panic!("the `{}` initial state is invalid: {}", #name, refusal)
                    });
                    #initial_validation
                    proposed
                }

                /// Validate a canonical state before the host adopts it on reload.
                fn validate(value: #root_import::#mirror) -> ::core::result::Result<(), __tembra_state::String> {
                    #exported_validation
                }
            }
        }
    };
    let scoped_code = quote! {
        ::#facade::__guest! {
            impl #ident {
                /// Apply the author's rule to a canonical state value.
                pub(crate) fn __tembra_state_guest_validate(&self)
                    -> ::core::result::Result<(), #root __tembra_state::String>
                {
                    #validate
                    ::core::result::Result::Ok(())
                }

                /// Read through a mirror whose owner and revision match the kernel cursor.
                pub(crate) fn __tembra_state_guest_read() -> Self {
                    Self::__tembra_state_from_mirror(#root #cache::snapshot().value)
                }

                /// Apply a closure once and accept either the stored or retained snapshot.
                pub(crate) fn __tembra_state_guest_update(
                    change: impl ::core::ops::FnOnce(&mut Self),
                ) -> ::core::result::Result<Self, #root __tembra_state::String> {
                    extern crate alloc;
                    use #scope_import as bindings;
                    let base = #root #cache::snapshot();
                    let mut value = Self::__tembra_state_from_mirror(base.value.clone());
                    change(&mut value);
                    let proposed = value.__tembra_state_to_mirror()?;
                    #update_validation
                    let patch = bindings::Patch {
                        #(#patches)*
                    };
                    let retained = match bindings::apply(base.cursor, #patch_argument) {
                        bindings::Commit::Stored(cursor) => bindings::Snapshot {
                            cursor,
                            value: proposed,
                        },
                        bindings::Commit::Retained(snapshot) => snapshot,
                    };
                    ::core::result::Result::Ok(Self::__tembra_state_from_mirror(
                        #root #cache::remember(retained),
                    ))
                }
            }
        }
    };
    (root_code, scoped_code)
}

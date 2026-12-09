//! Revision-checked guest mirrors and typed root-field patches.

use crate::{State, from_root, hook_path, import_module, supers, wit_state};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Ident;

/// Generate one bounded guest cache and the state's scoped accessors.
pub(crate) fn code(
    state: &State,
    schema: &wit_state::Schema,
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
    let snapshot = crate::type_ident(schema.helper("snapshot"));
    let patch = crate::type_ident(schema.helper("patch"));
    let commit = crate::type_ident(schema.helper("commit"));
    let refusal = crate::type_ident(schema.helper("refusal"));
    let initial_refusal = crate::type_ident(schema.initial_refusal());
    let validate = state
        .validator
        .as_ref()
        .map(|validator| quote! { self.#validator()?; });
    let initial_validation = state.validator.as_ref().map(|_| {
        quote! {
            #author::__tembra_state_from_mirror(proposed.clone())
                .__tembra_state_guest_validate()
                .map_err(exports::#init_ns::#init_package::#init_interface::#initial_refusal::Rule)?;
        }
    });
    let update_validation = state.validator.as_ref().map(|_| {
        quote! {
            Self::__tembra_state_from_mirror(proposed.clone())
                .__tembra_state_guest_validate()
                .map_err(|message| ::#facade::StateError::Refused {
                    reason: "state_validation".into(),
                    message,
                })?;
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
        let change = crate::type_ident(schema.helper(&format!("{spelling}-change")));
        if matches!(&field.ty, wit_state::Ty::List(_)) {
            let entry = crate::type_ident(schema.helper(&format!("{spelling}-entry")));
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
    let root_code = quote! {
        ::#facade::__guest! {
            #[doc(hidden)]
            pub(crate) mod #cache {
                use super::#import_ns::#import_package::#import_interface as bindings;
                use ::core::cell::RefCell;

                /// One generated mirror, replaced when another object or revision is current.
                struct Slot(RefCell<::core::option::Option<bindings::#snapshot>>);

                // SAFETY: components execute one export at a time on one thread. RefCell
                // checks reentrant access, and no borrow is held across a kernel import.
                unsafe impl ::core::marker::Sync for Slot {}

                static CACHE: Slot = Slot(RefCell::new(::core::option::Option::None));

                /// The accessor error of a kernel refusal.
                pub(crate) fn refused(refusal: bindings::#refusal) -> ::#facade::StateError {
                    match refusal {
                        bindings::#refusal::Outside => ::#facade::StateError::Outside,
                        bindings::#refusal::Cancelled => ::#facade::StateError::Cancelled,
                        bindings::#refusal::Unavailable(error) => {
                            ::#facade::StateError::from_parts(error.code, error.reason, error.message)
                        }
                    }
                }

                /// Read the current object snapshot, reusing only an acknowledged mirror.
                pub(crate) fn snapshot(allow_cancelled: bool)
                    -> ::core::result::Result<bindings::#snapshot, ::#facade::StateError>
                {
                    let cursor = match bindings::current() {
                        ::core::result::Result::Ok(cursor) => cursor,
                        ::core::result::Result::Err(bindings::#refusal::Cancelled)
                            if allow_cancelled =>
                        {
                            return bindings::read().map_err(refused);
                        }
                        ::core::result::Result::Err(error) => {
                            return ::core::result::Result::Err(refused(error));
                        }
                    };
                    let cached = CACHE.0.try_borrow().ok().and_then(|cache| {
                        cache
                            .as_ref()
                            .filter(|snapshot| {
                                snapshot.cursor.owner == cursor.owner
                                    && snapshot.cursor.revision == cursor.revision
                            })
                            .cloned()
                    });
                    if let ::core::option::Option::Some(snapshot) = cached {
                        return ::core::result::Result::Ok(snapshot);
                    }
                    let snapshot = bindings::read().map_err(refused)?;
                    if let ::core::result::Result::Ok(mut cache) = CACHE.0.try_borrow_mut() {
                        *cache = ::core::option::Option::Some(snapshot.clone());
                    }
                    ::core::result::Result::Ok(snapshot)
                }

                /// Keep only a snapshot acknowledged by the authoritative host.
                pub(crate) fn remember(snapshot: bindings::#snapshot) {
                    if let ::core::result::Result::Ok(mut cache) = CACHE.0.try_borrow_mut() {
                        *cache = ::core::option::Option::Some(snapshot);
                    }
                }
            }

            impl exports::#init_ns::#init_package::#init_interface::Guest for __TembraExports {
                /// Encode and validate the author's default as the initial state.
                fn initial() -> ::core::result::Result<
                    #root_import::#mirror,
                    exports::#init_ns::#init_package::#init_interface::#initial_refusal,
                > {
                    let value = <#author as ::core::default::Default>::default();
                    let proposed = value
                        .__tembra_state_to_mirror()
                        .map_err(exports::#init_ns::#init_package::#init_interface::#initial_refusal::Value)?;
                    #initial_validation
                    ::core::result::Result::Ok(proposed)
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
                pub(crate) fn __tembra_state_guest_read()
                    -> ::core::result::Result<Self, ::#facade::StateError>
                {
                    ::core::result::Result::Ok(Self::__tembra_state_from_mirror(
                        #root #cache::snapshot(true)?.value,
                    ))
                }

                /// Apply a closure once and accept either the stored or retained snapshot.
                pub(crate) fn __tembra_state_guest_update(
                    change: impl ::core::ops::FnOnce(&mut Self),
                ) -> ::core::result::Result<(), ::#facade::StateError> {
                    extern crate alloc;
                    use #scope_import as bindings;
                    let base = #root #cache::snapshot(false)?;
                    let mut value = Self::__tembra_state_from_mirror(base.value.clone());
                    change(&mut value);
                    let proposed = (|| {
                        let proposed = value
                            .__tembra_state_to_mirror()
                            .map_err(|message| ::#facade::StateError::Refused {
                                reason: "state".into(),
                                message,
                            })?;
                        #update_validation
                        ::core::result::Result::Ok(proposed)
                    })().map_err(|error| {
                        // Apply checks cancellation for valid candidates. Check refusals here too.
                        if let ::core::result::Result::Err(bindings::#refusal::Cancelled) =
                            bindings::current()
                        {
                            ::#facade::StateError::Cancelled
                        } else {
                            error
                        }
                    })?;
                    let patch = bindings::#patch {
                        #(#patches)*
                    };
                    let retained = match bindings::apply(base.cursor, #patch_argument) {
                        ::core::result::Result::Ok(bindings::#commit::Stored(cursor)) => {
                            bindings::#snapshot {
                                cursor,
                                value: proposed,
                            }
                        }
                        ::core::result::Result::Ok(bindings::#commit::Retained(snapshot)) => snapshot,
                        ::core::result::Result::Err(refusal) => {
                            return ::core::result::Result::Err(#root #cache::refused(refusal));
                        }
                    };
                    #root #cache::remember(retained);
                    ::core::result::Result::Ok(())
                }
            }
        }
    };
    (root_code, scoped_code)
}

//! Emit the guest cache runtime shared with its executable test harness.
use crate::typed_state::Schema;
use proc_macro2::TokenStream;
use quote::quote;

mod size;

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;

/// Emit one bounded owner cache without adding bounds to author types.
pub(super) fn code(schema: &Schema) -> TokenStream {
    let runtime: TokenStream = include_str!("cache_runtime.rs")
        .parse()
        .expect("the guest state cache runtime contains valid Rust tokens");
    let sizing = size::code(schema);
    quote! { #sizing #runtime }
}

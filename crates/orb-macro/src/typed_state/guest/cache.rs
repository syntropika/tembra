//! Emit the guest cache runtime shared with its executable test harness.
use proc_macro2::TokenStream;

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;

/// Emit one bounded owner cache without adding bounds to author types.
pub(super) fn code() -> TokenStream {
    include_str!("cache_runtime.rs")
        .parse()
        .expect("the guest state cache runtime contains valid Rust tokens")
}

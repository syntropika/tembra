//! An edition 2021 `no_std` stateful guest, whose module brings the freestanding runtime for wasm32: its allocator, and a
//! panic handler that the facade drops when one of its features links std.
#![cfg_attr(target_arch = "wasm32", no_std)]
extern crate alloc;

#[tembra::orb(package = "example:greeter@1.0.0", no_std)]
pub mod greeter {
    pub mod greeting {
        use alloc::{format, string::String};

        /// Calls retained through a typed state interface, without author serialization derives.
        #[state]
        #[derive(Default)]
        pub struct Calls {
            pub totals: alloc::vec::Vec<u64>,
        }

        /// Greets.
        #[service]
        pub struct Greeting;

        impl Greeting {
            /// Greet `name`.
            pub fn hello(name: String) -> String {
                let _ = Calls::update(|calls| calls.totals.push(1));
                format!("Hello, {name}!")
            }
        }
    }
}

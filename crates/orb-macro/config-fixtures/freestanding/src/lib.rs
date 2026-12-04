//! An edition 2021 stateful guest brings the freestanding runtime for wasm32.
//! Its panic handler yields to std when a facade feature links it.
#![cfg_attr(target_arch = "wasm32", no_std)]
extern crate alloc;

#[tembra::orb(package = "example:greeter@1.0.0", no_std)]
pub mod greeter {
    pub mod greeting {
        use alloc::{format, string::String};

        /// Calls retained through a typed state interface, without author serialization derives.
        #[state]
        pub struct Calls {
            pub totals: alloc::vec::Vec<u64>,
            pub outcome: Result<String, String>,
        }

        impl Default for Calls {
            /// Keep both populated WIT result sides type-checked without author derives.
            fn default() -> Self {
                Self {
                    totals: alloc::vec::Vec::new(),
                    outcome: Ok(String::new()),
                }
            }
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

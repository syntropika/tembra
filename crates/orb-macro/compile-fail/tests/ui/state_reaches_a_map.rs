#[tembra::orb(package = "example:catalog@1.0.0")]
mod catalog {
    pub mod shelf {
        use std::collections::BTreeMap;

        #[state]
        #[derive(Default)]
        pub struct Stock {
            pub counts: BTreeMap<String, u32>,
        }

        #[service]
        pub struct Shelf;

        impl Shelf {
            pub fn size() -> u32 {
                0
            }
        }
    }
}

fn main() {}

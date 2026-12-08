#[tembra::orb(package = "example:ledger@1.0.0", wit = "consumed/counters")]
mod ledger {
    pub mod keeper {
        use super::book;

        #[state]
        #[derive(Default)]
        pub struct Kept {
            pub last: Option<book::Entry>,
        }

        #[service("example:counters/book@1.0.0")]
        pub struct Keeper;

        impl Keeper {
            pub fn add(entry: book::Entry) -> u32 {
                let _ = entry;
                0
            }

            pub fn total() -> i64 {
                0
            }
        }

        #[wit_resource]
        pub struct Cursor;

        impl Cursor {
            #[constructor]
            pub fn new() -> Self {
                Cursor
            }

            pub fn position(&self) -> u32 {
                0
            }
        }
    }
}

fn main() {}

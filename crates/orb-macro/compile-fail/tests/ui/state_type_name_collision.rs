#[tembra::orb(package = "example:naming@1.0.0")]
mod naming {
    pub mod left {
        pub struct Entry {
            pub id: u64,
        }
    }

    pub mod right {
        pub struct Entry {
            pub title: String,
        }
    }

    pub mod ledger {
        use super::{left, right};

        pub struct LeftEntry {
            pub date: u64,
        }

        #[state]
        pub struct Book {
            pub pending: left::Entry,
            pub archived: right::Entry,
            pub last: LeftEntry,
        }

        #[service]
        pub struct Ledger;

        impl Ledger {
            pub fn read() -> u32 {
                0
            }
        }
    }
}

fn main() {}

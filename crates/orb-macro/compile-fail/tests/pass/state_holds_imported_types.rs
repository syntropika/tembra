#[tembra::orb(
    package = "example:archive@1.0.0",
    wit = "consumed/counters",
    import = "example:counters/book@1.0.0",
    import("example:counters/counter@1.0.0", keyed)
)]
mod archive {
    pub mod shelf {
        use super::{book, counter_ref as counter};

        #[state]
        #[derive(Default)]
        pub struct Kept {
            pub last: Option<counter::Tally>,
            pub entries: Vec<book::Entry>,
        }

        #[service]
        pub struct Shelf;

        impl Shelf {
            pub fn kept() -> u32 {
                Kept::update(|kept| {
                    kept.entries.push(book::Entry {
                        label: String::from("first"),
                        amount: 1,
                    });
                })
                .and_then(|()| Kept::read()).map_or(0, |kept| kept.entries.len() as u32)
            }
        }
    }
}

fn main() {}

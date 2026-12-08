#[tembra::orb(package = "example:counter@1.0.0")]
mod tally {
    pub mod counter {
        #[state]
        #[derive(Default)]
        pub struct Tally {
            pub total: usize,
        }

        #[service]
        pub struct Counter;

        impl Counter {
            pub fn count() -> u32 {
                0
            }
        }
    }
}

fn main() {}

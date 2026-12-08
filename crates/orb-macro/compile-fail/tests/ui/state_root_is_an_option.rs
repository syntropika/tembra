#[tembra::orb(package = "example:progress@1.0.0")]
mod progress {
    pub mod tracker {
        pub struct Model {
            pub done: u32,
        }

        #[state]
        pub type Latest = Option<Model>;

        #[service]
        pub struct Tracker;

        impl Tracker {
            pub fn done() -> u32 {
                0
            }
        }
    }
}

fn main() {}

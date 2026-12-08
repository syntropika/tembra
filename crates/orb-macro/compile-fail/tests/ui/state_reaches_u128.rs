#[tembra::orb(package = "example:ids@1.0.0")]
mod ids {
    pub mod issuer {
        #[state]
        #[derive(Default)]
        pub struct Issued {
            pub last: Option<u128>,
        }

        #[service]
        pub struct Issuer;

        impl Issuer {
            pub fn count() -> u32 {
                0
            }
        }
    }
}

fn main() {}

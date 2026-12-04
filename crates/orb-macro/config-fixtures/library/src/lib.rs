//! A library whose other targets hold Orb modules of their own: an integration test, a bench, a
//! binary and an example. Only the library's module is the crate's Orb, so only it writes the
//! crate's WIT and TypeScript clients.

#[tembra::orb(
    package = "example:shelf@1.0.0",
    wit = "wit",
    contract = "contract/library",
    ts_client = "browser/clients",
)]
pub mod shelf {
    pub mod books {
        /// The shelf.
        #[service]
        pub struct Books;

        impl Books {
            /// How many books the shelf holds.
            pub fn count() -> u32 {
                3
            }
        }
    }

    pub mod search {
        use super::catalog;

        /// Implement the supplied catalog WIT interface.
        #[service("example:library/catalog@1.0.0")]
        pub struct Search;

        impl Search {
            /// Look up the shelf number of a volume.
            pub fn lookup_volume(query: catalog::Query) -> u64 {
                query.volume
            }
        }
    }
}

//! State schema revisions whose service method signatures stay unchanged.

#[tembra::orb(package = "example:state-schema@1.0.0")]
pub mod original {
    pub mod ledger {
        /// A wide integer and a string have distinct schema positions.
        #[state]
        pub struct Balance {
            pub amount: u64,
            pub label: String,
        }

        impl Default for Balance {
            fn default() -> Self {
                Self {
                    amount: 42,
                    label: String::from("stable"),
                }
            }
        }

        #[service]
        pub struct Ledger;

        impl Ledger {
            /// Describe the retained value without exposing its type in the service contract.
            pub fn describe() -> String {
                let balance = Balance::read().expect("a call of the owner reads it");
                format!("{}:{}", balance.amount, balance.label)
            }
        }
    }
}

#[tembra::orb(package = "example:state-schema@1.0.0")]
pub mod changed_type {
    pub mod ledger {
        /// The decimal text has the same private wire spelling as the previous integer.
        #[state]
        pub struct Balance {
            pub amount: String,
            pub label: String,
        }

        impl Default for Balance {
            fn default() -> Self {
                Self {
                    amount: String::from("42"),
                    label: String::from("stable"),
                }
            }
        }

        #[service]
        pub struct Ledger;

        impl Ledger {
            /// Describe the string value with the same public method signature.
            pub fn describe() -> String {
                let balance = Balance::read().expect("a call of the owner reads it");
                format!("{}:{}", balance.amount, balance.label)
            }
        }
    }
}

#[tembra::orb(package = "example:state-schema@1.0.0")]
pub mod changed_name {
    pub mod ledger {
        /// Renaming a field also changes the structural state schema.
        #[state]
        pub struct Balance {
            pub amount: u64,
            pub caption: String,
        }

        impl Default for Balance {
            fn default() -> Self {
                Self {
                    amount: 42,
                    caption: String::from("stable"),
                }
            }
        }

        #[service]
        pub struct Ledger;

        impl Ledger {
            /// Describe the renamed value with the same public method signature.
            pub fn describe() -> String {
                let balance = Balance::read().expect("a call of the owner reads it");
                format!("{}:{}", balance.amount, balance.caption)
            }
        }
    }
}

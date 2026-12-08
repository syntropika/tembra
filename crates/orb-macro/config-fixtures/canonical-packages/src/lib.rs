//! Compose canonical packages without a copied dependency tree.
#[tembra::orb(
    package = "example:composed@1.0.0",
    wit = ["wit/model", "wit/metadata", "wit/tools", "wit/context"],
    contract = env!("OUT_DIR"),
    import = "example:model-agent/agent@1.0.0"
)]
pub mod composed {
    pub mod implementation {
        use super::agent;
        /// A record derived from a canonical imported type.
        pub struct Session {
            pub model: agent::Model,
        }
        /// Inspect the imported model.
        #[service]
        pub struct Api;
        impl Api {
            /// Preserve the canonical package identity inside a derived record.
            pub async fn describe() -> Result<Session, String> {
                Ok(Session {
                    model: agent::describe().await.map_err(|error| error.to_string())?,
                })
            }
        }
    }
}

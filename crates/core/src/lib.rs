//! A language-neutral kernel for orbs, managed objects and versioned operations.
//!
//! The kernel stores opaque value and callback identities. The adapter that issued an identity
//! owns its value, performs validation, and executes user code outside kernel borrows.

mod context_values;
mod error;
mod hooks;
mod host;
mod index;
mod model;
mod program;
mod state;
mod subscriptions;
pub mod telemetry;

pub use context_values::*;
pub use error::{Code, Error, Reason, Result};
pub use hooks::*;
pub use host::{Disposal, Host};
pub use model::*;
pub use program::{Completion, Effect, Replacement, Scope, Step};
pub use state::{PreparedState, Snapshot};
pub use subscriptions::*;

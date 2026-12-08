//! Managed Rust orbs over the language-neutral Tembra kernel.
mod clock;
pub mod codec;
mod hooks;
mod host;
mod orb;
pub mod portable;
mod state;
mod wit_state;
pub use clock::Clock;
pub use wit_state::{StateContract, WitState};
mod events;
mod readable;
#[cfg(feature = "rpc")]
pub mod rpc;
pub use events::{Detach, EventHandler, EventOptions, EventSource};
pub use readable::{Observation, Readable};

pub use hooks::{Hook, HookHandle};
pub use host::{
    AcquisitionOptions, Cancellation, Context, Declaration, ForeignNotification, Host, IssuedCall,
    LogRecord, Reference, Resource, ResourceKey, ResourceSignal, TaskScope,
};
pub use orb::{Codec, Orb, Provider, Service};
/// The JSON crate the codecs `#[tembra::orb]` generates read and write portable values with: an
/// Orb crate names it through the facade, with no dependency of its own.
#[doc(hidden)]
pub use serde_json;
pub use state::{InternalState, State};
pub use tembra_core as core;
pub use tembra_core::{Code, Error, Result};

#[cfg(test)]
mod state_handle_tests;
#[cfg(test)]
mod wit_state_fixture;
#[cfg(test)]
mod wit_state_tests;

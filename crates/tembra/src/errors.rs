//! The typed errors of the accessors that `#[tembra::orb]` generates for states and resources.
//!
//! Native and component builds return the same values for the same calls.
extern crate alloc;

use alloc::string::String;
use core::fmt;

/// Why a `#[state]` accessor did not read or store a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateError {
    /// No object of the state's service runs this code: a `#[create]`, a task, a hook
    /// contribution, a resource's open or close, another service's method, or a future spawned
    /// off the call.
    Outside,
    /// The call was cancelled. The kernel kept the previous value.
    Cancelled,
    /// The WIT value check or the `#[validate]` rule refused the candidate. The kernel kept the
    /// previous value.
    Refused(String),
    /// The kernel refused the operation for another reason, such as replaced code.
    Unavailable(String),
}

impl fmt::Display for StateError {
    /// Write the reason as one short sentence, or the message of a refusal.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Outside => formatter.write_str("no object of the state's service runs this code"),
            Self::Cancelled => formatter.write_str("the call was cancelled"),
            Self::Refused(message) | Self::Unavailable(message) => formatter.write_str(message),
        }
    }
}

impl core::error::Error for StateError {}

/// Why a `#[resource]`'s `with` did not run its closure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceError {
    /// No call of an object or Orb that declares the resource runs this code.
    Outside,
    /// The resource is not open: before its open, after its close, or after a failed open.
    Closed,
    /// The closure of another `with` of the same value is running.
    Busy,
}

impl fmt::Display for ResourceError {
    /// Write the reason as one short sentence.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Outside => "no call of an owner of the resource runs this code",
            Self::Closed => "the resource is not open",
            Self::Busy => "another use of the resource is running",
        })
    }
}

impl core::error::Error for ResourceError {}

#[cfg(feature = "host")]
impl From<StateError> for tembra_runtime::Error {
    /// Keep the kind of the refusal as the code and reason of a call's error.
    fn from(error: StateError) -> Self {
        use tembra_runtime::core::{Code, Reason};
        let message = alloc::string::ToString::to_string(&error);
        let (code, reason) = match error {
            StateError::Outside => (Code::Forbidden, Reason::StateOwner),
            StateError::Cancelled => (Code::Cancelled, Reason::State),
            StateError::Refused(_) => (Code::Invalid, Reason::StateValidation),
            StateError::Unavailable(_) => (Code::Unavailable, Reason::State),
        };
        Self::new(code, reason, message)
    }
}

#[cfg(feature = "host")]
impl From<ResourceError> for tembra_runtime::Error {
    /// Keep the kind of the refusal as the code and reason of a call's error.
    fn from(error: ResourceError) -> Self {
        use tembra_runtime::core::{Code, Reason};
        let code = match error {
            ResourceError::Outside => Code::Forbidden,
            ResourceError::Closed => Code::Unavailable,
            ResourceError::Busy => Code::Conflict,
        };
        Self::new(
            code,
            Reason::Resource,
            alloc::string::ToString::to_string(&error),
        )
    }
}

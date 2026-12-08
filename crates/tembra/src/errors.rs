//! The typed errors of the accessors that `#[tembra::orb]` generates for states and resources.
//!
//! Native and component builds return the same values for the same calls.
extern crate alloc;

use alloc::string::String;
use core::fmt;

/// Why an Orb could not use the current call's context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextError {
    /// This code is running outside a callback of this Orb.
    Outside,
    /// The callback has no live context for this operation.
    Unavailable,
}

impl fmt::Display for ContextError {
    /// Describe why the context operation failed.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Outside => "no call of this Orb runs this code",
            Self::Unavailable => "the context operation is unavailable",
        })
    }
}

impl core::error::Error for ContextError {}

#[cfg(feature = "host")]
impl From<ContextError> for tembra_runtime::Error {
    /// Report a missing or unavailable call through the runtime.
    fn from(error: ContextError) -> Self {
        use tembra_runtime::core::{Code, Reason};
        let code = match error {
            ContextError::Outside => Code::Forbidden,
            ContextError::Unavailable => Code::Unavailable,
        };
        Self::new(
            code,
            Reason::Context,
            alloc::string::ToString::to_string(&error),
        )
    }
}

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
    Refused { reason: String, message: String },
    /// The kernel refused the operation for another reason, such as replaced code.
    Unavailable {
        code: String,
        reason: String,
        message: String,
    },
}

impl StateError {
    /// Keep a refusal's original code and reason across native and component boundaries.
    #[doc(hidden)]
    pub fn from_parts(code: String, reason: String, message: String) -> Self {
        match (code.as_str(), reason.as_str()) {
            ("invalid", "state" | "state_validation") => Self::Refused { reason, message },
            ("forbidden", "state_owner") => Self::Outside,
            ("cancelled", _) => Self::Cancelled,
            _ => Self::Unavailable {
                code,
                reason,
                message,
            },
        }
    }

    /// The kernel code of the refusal.
    pub fn code(&self) -> &str {
        match self {
            Self::Outside => "forbidden",
            Self::Cancelled => "cancelled",
            Self::Refused { .. } => "invalid",
            Self::Unavailable { code, .. } => code,
        }
    }

    /// The kernel reason of the refusal.
    pub fn reason(&self) -> &str {
        match self {
            Self::Outside => "state_owner",
            Self::Cancelled => "state",
            Self::Refused { reason, .. } | Self::Unavailable { reason, .. } => reason,
        }
    }
}

impl fmt::Display for StateError {
    /// Write the reason as one short sentence, or the message of a refusal.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Outside => formatter.write_str("no object of the state's service runs this code"),
            Self::Cancelled => formatter.write_str("the call was cancelled"),
            Self::Refused { message, .. } | Self::Unavailable { message, .. } => {
                formatter.write_str(message)
            }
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
        use tembra_runtime::core::Code;
        match error {
            StateError::Refused { reason, message } => Self::new(Code::Invalid, reason, message),
            StateError::Unavailable {
                code,
                reason,
                message,
            } => Self::new(
                Code::parse(&code).unwrap_or(Code::Unavailable),
                reason,
                message,
            ),
            error => Self::new(
                Code::parse(error.code()).unwrap_or(Code::Unavailable),
                error.reason(),
                alloc::string::ToString::to_string(&error),
            ),
        }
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

#[cfg(all(test, feature = "host"))]
mod tests {
    use super::*;
    use tembra_runtime::{Error, core::Code};

    #[test]
    fn question_mark_preserves_state_refusal_codes_and_reasons() {
        fn propagate(error: StateError) -> tembra_runtime::Result<()> {
            Err(error)?;
            Ok(())
        }

        for (code, reason) in [
            (Code::Invalid, "state"),
            (Code::Invalid, "state_validation"),
            (Code::Gone, "state"),
            (Code::Conflict, "upgrade_conflict"),
        ] {
            let state =
                StateError::from_parts(code.as_str().into(), reason.into(), "refused".into());
            assert_eq!(propagate(state), Err(Error::new(code, reason, "refused")));
        }
    }
}

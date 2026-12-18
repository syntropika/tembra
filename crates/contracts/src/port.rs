//! Typed data requests share one contract implementation across platform bindings.
use crate::{Binding, Grants, OrbProvider, PreparedContract};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use tembra_core::{Code, Error, Result};

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Request {
    Describe {},
    DeniedResult {
        slot: u32,
    },
    State {
        service: String,
        action: String,
        #[serde(default)]
        value: Value,
        #[serde(default)]
        patch: Value,
    },
    /// Select providers, check profiles and grants, plan, and map Orb imports in one exchange.
    Install {
        name: String,
        api_version: u32,
        #[serde(default)]
        requires: BTreeMap<String, OrbProvider>,
        #[serde(default)]
        denied_imports: BTreeSet<String>,
        #[serde(default)]
        grants: Grants,
        #[serde(default)]
        filesystem: BTreeSet<String>,
        #[serde(default)]
        network: BTreeSet<String>,
        /// HTTP provider keys; separate from `network` so a host may back them differently.
        #[serde(default)]
        http: BTreeSet<String>,
    },
    Implementation {
        name: String,
        api_version: u32,
        value: crate::Implementation,
        #[serde(default)]
        bindings: BTreeMap<String, Binding>,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Response<T> {
    Ok(T),
    Error(Failure),
}

#[derive(Serialize)]
struct Failure {
    code: &'static str,
    reason: String,
    message: String,
}

/// Preserve structured diagnostics without adding serde to the lifecycle kernel.
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self {
            code: error.code.as_str(),
            reason: error.reason,
            message: error.message,
        }
    }
}

/// Convert parser and value diagnostics at the contract boundary.
fn invalid(error: impl ToString) -> Error {
    Error::new(Code::Invalid, "wit_contract", error.to_string())
}

/// Encode structured contract diagnostics through the common platform boundary.
pub fn envelope<T: Serialize>(result: Result<T>) -> String {
    let response = match result {
        Ok(value) => Response::Ok(value),
        Err(error) => Response::Error(error.into()),
    };
    serde_json::to_string(&response).expect("serializable contract response")
}

impl PreparedContract {
    /// Decode a complete typed request before performing any planning or validation.
    pub fn request(&self, packet: &str) -> String {
        envelope(
            serde_json::from_str::<Request>(packet)
                .map_err(invalid)
                .and_then(|request| self.query(request, false)),
        )
    }

    /// Serve the bounded capability profile of an already verified compiled component.
    pub fn request_resources(&self, packet: &str) -> String {
        envelope(
            serde_json::from_str::<Request>(packet)
                .map_err(invalid)
                .and_then(|request| self.query(request, true)),
        )
    }

    /// Check the data lane of a capability call; attachments are checked by its executor.
    pub fn validate_resource_packet(&self, slot: u32, arguments: bool, value: &str) -> String {
        if arguments
            && value.as_bytes().first() == Some(&b'{')
            && self.states().values().any(|state| state.validate == slot)
        {
            return self.validate_state_argument(slot, value);
        }
        if let Some(bound) = self.slots().get(slot as usize)
            && !bound.exports
            && self
                .references()
                .contains_key(&self.side(false)[bound.entry as usize].key)
        {
            return self.validate_packet(slot, arguments, value);
        }
        envelope(
            serde_json::from_str::<Value>(value)
                .map_err(invalid)
                .and_then(|value| {
                    self.from_resource_wire(slot, arguments, value)
                        .map_err(invalid)
                })
                .map(|_| Value::Null),
        )
    }

    /// Validate a JSON-encoded executor-packet value through a bound slot and return the result
    /// envelope. WIT `u64`/`s64` positions must be canonical decimal strings, the packet wire
    /// form that [`Self::from_wire`] accepts.
    pub fn validate_packet(&self, slot: u32, arguments: bool, value: &str) -> String {
        if arguments
            && value.as_bytes().first() == Some(&b'{')
            && self.states().values().any(|state| state.validate == slot)
        {
            return self.validate_state_argument(slot, value);
        }
        envelope(
            serde_json::from_str::<Value>(value)
                .map_err(invalid)
                .and_then(|value| self.validate_wire(slot, arguments, &value).map_err(invalid))
                .map(|()| Value::Null),
        )
    }

    /// Check the bare WIT record of an initializer's single validation argument.
    fn validate_state_argument(&self, slot: u32, text: &str) -> String {
        envelope(
            serde_json::from_str::<Value>(text)
                .map_err(invalid)
                .and_then(|value| {
                    let function = self.state_function(slot);
                    let [argument] = function.params.as_slice() else {
                        return Err(invalid("expected one WIT state argument"));
                    };
                    self.validate(crate::validate::Form::Wire, argument.ty, &value, 0)
                        .map_err(invalid)
                }),
        )
    }

    /// Reject export and selected Orb-import signatures outside the interpreter value profile.
    pub fn check_profiles(&self, bindings: &BTreeMap<String, Binding>) -> Result<()> {
        self.check_install_profiles(bindings, false)
    }

    /// Check the export profile and the imports that use the selected transport.
    fn check_install_profiles(
        &self,
        bindings: &BTreeMap<String, Binding>,
        resources: bool,
    ) -> Result<()> {
        let check_import = if resources {
            self.check_resource_profile().map_err(invalid)?;
            Self::check_import_resource_profile
        } else {
            self.check_value_profile().map_err(|error| {
                Error::new(Code::Unsupported, "wit_value_profile", error.to_string())
            })?;
            Self::check_import_value_profile
        };
        for (name, binding) in bindings {
            if matches!(binding, Binding::Orb { .. })
                || matches!(binding, Binding::Denied) && !name.starts_with("wasi:")
            {
                check_import(self, name).map_err(invalid)?;
            }
        }
        Ok(())
    }

    /// Encode a denial in an import's own WIT result when it can represent the error.
    pub fn denied_result(&self, slot: u32) -> Option<Value> {
        let error = crate::permission_required();
        [
            serde_json::json!({"tag": "err", "val": {
                "code": error.code.as_str(), "reason": error.reason, "message": error.message
            }}),
            serde_json::json!({"tag": "err", "val": "forbidden/permission_required"}),
        ]
        .into_iter()
        .find(|value| self.from_resource_wire(slot, false, value.clone()).is_ok())
    }

    /// Require a compatible error result before linking a denied compiled function.
    pub fn check_denied_result(&self, slot: u32) -> Result<Value> {
        self.denied_result(slot).ok_or_else(|| {
            invalid("a denied compiled import must return a compatible WIT result error")
        })
    }

    /// Answer the install-time metadata queries; value checks use bound slots instead.
    fn query(&self, request: Request, resources: bool) -> Result<Value> {
        match request {
            Request::Describe {} => Ok(self.describe()),
            Request::DeniedResult { slot } => self.check_denied_result(slot),
            Request::State {
                service,
                action,
                value,
                patch,
            } => {
                let state = self
                    .states()
                    .get(&service)
                    .ok_or_else(|| invalid("unknown WIT state service"))?;
                if action == "patch" {
                    self.validate_state_patch_wire(state, &patch)
                        .map_err(invalid)?;
                    return Ok(patch);
                }
                let native = if action == "from-portable" {
                    self.state_from_portable(state, &value).map_err(invalid)?
                } else {
                    self.state_from_wire(state, value).map_err(invalid)?
                };
                match action.as_str() {
                    "apply" => {
                        let args = serde_json::json!([{"owner":"0", "revision":"0"}, patch]);
                        let args = self.from_wire(state.apply, true, args).map_err(invalid)?;
                        let candidate = self
                            .apply_state_patch(state, &native, &args[1])
                            .map_err(invalid)?;
                        self.state_to_wire(state, candidate).map_err(invalid)
                    }
                    "portable" => self.state_to_portable(state, native).map_err(invalid),
                    "from-portable" => self.state_to_wire(state, native).map_err(invalid),
                    _ => Err(invalid("unknown WIT state action")),
                }
            }
            Request::Install {
                name,
                api_version,
                requires,
                denied_imports,
                grants,
                filesystem,
                network,
                http,
            } => {
                let bindings = self.providers_with_denials(&requires, &grants, &denied_imports)?;
                self.check_install_profiles(&bindings, resources)?;
                let plan = self.plan(&name, api_version, &bindings).map_err(invalid)?;
                grants.check(&plan.host_imports, &filesystem, &network, &http)?;
                Ok(serde_json::json!({
                    "bindings": bindings,
                    "plan": plan.describe(),
                    "importServices": self.import_services(&bindings).map_err(invalid)?,
                }))
            }
            Request::Implementation {
                name,
                api_version,
                value,
                bindings,
            } => {
                self.check_install_profiles(&bindings, resources)?;
                let services = self
                    .check_implementation(&name, api_version, value.clone())
                    .map_err(invalid)?;
                let ingress = self.check_ingress(&name, &value).map_err(invalid)?;
                let hooks = self.check_hooks(&value, &bindings).map_err(invalid)?;
                let mut plan = self.plan(&name, api_version, &bindings).map_err(invalid)?;
                hooks.apply(&mut plan);
                let mut checked = serde_json::json!({ "services": services, "hooks": hooks, "plan": plan.describe() });
                // The host-local incoming HTTP handler, never an ordinary portable service.
                if let Some(ingress) = ingress {
                    checked["ingress"] = serde_json::to_value(ingress).map_err(invalid)?;
                }
                Ok(checked)
            }
        }
    }
}

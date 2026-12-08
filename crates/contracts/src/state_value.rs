//! Shared checked patches and lossless portable projections for typed state.
use crate::{Error, Kind, PreparedContract, StateBinding, Ty, states::invalid, validate::Form};
use serde_json::{Value, json};

impl PreparedContract {
    /// Apply a checked field patch atomically to a native snapshot without invoking guest code.
    pub fn apply_state_patch(
        &self,
        state: &StateBinding,
        current: &Value,
        patch: &Value,
    ) -> Result<Value, Error> {
        self.checked_state(state)?;
        self.validate_state(state, current)?;
        let checked = self.prepare_state_patch(state, patch)?;
        // A valid base and payload-checked field replacements preserve the checked state graph.
        checked.candidate(current)
    }

    /// Project typed wide integers and unsafe integral floats to lossless portable tags.
    pub fn state_to_portable(&self, state: &StateBinding, value: &Value) -> Result<Value, Error> {
        self.checked_state(state)?;
        let ty = self.state_value(state)?;
        self.validate(Form::Native, ty, value, 0)?;
        let mut value = value.clone();
        self.state_project(ty, &mut value, false)?;
        Ok(value)
    }

    /// Decode portable numeric tags according to the checked state graph, preserving strings.
    pub fn state_from_portable(&self, state: &StateBinding, value: &Value) -> Result<Value, Error> {
        self.checked_state(state)?;
        let mut value = value.clone();
        let ty = self.state_value(state)?;
        self.state_project(ty, &mut value, true)?;
        self.validate(Form::Native, ty, &value, 0)?;
        Ok(value)
    }

    /// Check a native state value against the service's state type.
    ///
    /// WIT `u64`/`s64` positions must hold exact JSON numbers.
    pub fn validate_state(&self, state: &StateBinding, value: &Value) -> Result<(), Error> {
        self.validate(Form::Native, self.state_value(state)?, value, 0)
    }

    /// Check a native state value and spell its WIT `u64`/`s64` positions as wire strings.
    pub fn state_to_wire(&self, state: &StateBinding, mut value: Value) -> Result<Value, Error> {
        let ty = self.state_value(state)?;
        self.validate(Form::Native, ty, &value, 0)?;
        self.respell(ty, &mut value)?;
        Ok(value)
    }

    /// Check a wire state value and spell its WIT `u64`/`s64` positions as exact numbers.
    pub fn state_from_wire(&self, state: &StateBinding, mut value: Value) -> Result<Value, Error> {
        let ty = self.state_value(state)?;
        self.validate(Form::Wire, ty, &value, 0)?;
        self.respell(ty, &mut value)?;
        Ok(value)
    }

    /// Visit declared numeric positions; arbitrary string contents never imply a number.
    fn state_project(&self, ty: Ty, value: &mut Value, decode: bool) -> Result<(), Error> {
        match ty {
            Ty::U64 | Ty::S64 => {
                if decode {
                    let tag = value
                        .as_object()
                        .filter(|o| o.len() == 1)
                        .and_then(|o| o.get("$tembra"))
                        .and_then(Value::as_array)
                        .filter(|a| a.len() == 2 && a[0] == "bigint")
                        .and_then(|a| a[1].as_str())
                        .ok_or_else(|| Error("expected portable bigint tag".into()))?;
                    if !crate::validate::canonical_integer(tag, ty == Ty::S64) {
                        return Err(Error("noncanonical portable bigint".into()));
                    }
                    let native = if ty == Ty::U64 {
                        Value::from(tag.parse::<u64>().map_err(|_| invalid())?)
                    } else {
                        Value::from(tag.parse::<i64>().map_err(|_| invalid())?)
                    };
                    *value = native;
                } else {
                    *value = json!({"$tembra": ["bigint", value.to_string()]});
                }
            }
            Ty::F32 | Ty::F64 => {
                if decode && value.is_object() {
                    let text = value
                        .as_object()
                        .filter(|o| o.len() == 1)
                        .and_then(|o| o.get("$tembra"))
                        .and_then(Value::as_array)
                        .filter(|a| a.len() == 2 && a[0] == "float")
                        .and_then(|a| a[1].as_str())
                        .ok_or_else(invalid)?;
                    if text.trim() != text {
                        return Err(invalid());
                    }
                    let number = serde_json::from_str::<serde_json::Number>(text)
                        .map_err(|_| invalid())?
                        .as_f64()
                        .filter(|n| n.is_finite())
                        .ok_or_else(invalid)?;
                    if !unsafe_integral_float(number) {
                        return Err(invalid());
                    }
                    *value = Value::from(number);
                } else if !decode {
                    let number = value.as_f64().ok_or_else(invalid)?;
                    if unsafe_integral_float(number) {
                        let spelling = serde_json::Number::from_f64(number)
                            .ok_or_else(invalid)?
                            .to_string();
                        *value = json!({"$tembra": ["float", spelling]});
                    }
                }
            }
            Ty::Ref(id) => match self.kind(id) {
                Kind::Alias(inner) => self.state_project(*inner, value, decode)?,
                Kind::Option(inner) => {
                    if !value.is_null() {
                        self.state_project(*inner, value, decode)?;
                    }
                }
                Kind::List(inner) => {
                    for value in value.as_array_mut().ok_or_else(invalid)? {
                        self.state_project(*inner, value, decode)?;
                    }
                }
                Kind::Record(fields) => {
                    let object = value.as_object_mut().ok_or_else(invalid)?;
                    for (field, name) in fields.iter().zip(self.spellings(id)) {
                        self.state_project(
                            field.ty,
                            object.get_mut(&**name).ok_or_else(invalid)?,
                            decode,
                        )?;
                    }
                }
                Kind::Tuple(types) => {
                    let values = value
                        .as_array_mut()
                        .filter(|v| v.len() == types.len())
                        .ok_or_else(invalid)?;
                    for (ty, value) in types.iter().zip(values) {
                        self.state_project(*ty, value, decode)?;
                    }
                }
                Kind::Variant(cases) => {
                    let case = cases
                        .iter()
                        .find(|c| Some(c.name.as_str()) == value["tag"].as_str())
                        .ok_or_else(invalid)?;
                    if let Some(ty) = case.ty {
                        self.state_project(ty, value.get_mut("val").ok_or_else(invalid)?, decode)?;
                    }
                }
                Kind::Result { ok, err } => {
                    let ty = match value["tag"].as_str() {
                        Some("ok") => *ok,
                        Some("err") => *err,
                        _ => return Err(invalid()),
                    };
                    if let Some(ty) = ty {
                        self.state_project(ty, value.get_mut("val").ok_or_else(invalid)?, decode)?;
                    }
                }
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }
}

/// Identify floats that a general JSON boundary cannot distinguish from lossy integers.
fn unsafe_integral_float(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0 && value.abs() > 9_007_199_254_740_991.0
}

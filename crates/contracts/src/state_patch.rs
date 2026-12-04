//! Prepared changes expose checked payloads without accepting an unvalidated state snapshot.
use crate::{Error, PreparedContract, StateBinding, states::invalid, validate::Form};
use serde_json::Value;
use std::collections::BTreeSet;

/// One payload-checked change to a root field.
#[derive(Debug)]
pub enum StateFieldChange<'a> {
    Set(&'a Value),
    Update(Vec<(usize, &'a Value)>),
}

/// A patch whose field cases, payload types and distinct indices match a checked state ABI.
#[derive(Debug)]
pub struct CheckedStatePatch<'a> {
    changes: Vec<(&'a str, StateFieldChange<'a>)>,
}

impl<'a> CheckedStatePatch<'a> {
    /// Read only the changed fields; unchanged fields need no application work.
    pub fn changes(&self) -> &[(&'a str, StateFieldChange<'a>)] {
        &self.changes
    }

    /// Derive operations only after validating their entire WIT patch shape.
    fn new(patch: &'a Value) -> Result<Self, Error> {
        let mut changes = Vec::new();
        for (name, change) in patch.as_object().ok_or_else(invalid)? {
            match change["tag"].as_str() {
                Some("keep") => {}
                Some("set" | "replace") => changes.push((
                    name.as_str(),
                    StateFieldChange::Set(change.get("val").ok_or_else(invalid)?),
                )),
                Some("update") => {
                    let mut seen = BTreeSet::new();
                    let mut entries = Vec::new();
                    for entry in change["val"].as_array().ok_or_else(invalid)? {
                        let index = entry["index"].as_u64().ok_or_else(invalid)?;
                        if !seen.insert(index) {
                            return Err(Error("state list update repeats an index".into()));
                        }
                        entries.push((
                            usize::try_from(index).map_err(|_| invalid())?,
                            entry.get("value").ok_or_else(invalid)?,
                        ));
                    }
                    changes.push((name.as_str(), StateFieldChange::Update(entries)));
                }
                _ => return Err(invalid()),
            }
        }
        Ok(Self { changes })
    }

    /// Clone a checked current state only after every indexed change is in bounds.
    pub(crate) fn candidate(&self, current: &Value) -> Result<Value, Error> {
        for (name, change) in &self.changes {
            if let StateFieldChange::Update(entries) = change {
                let list = current
                    .get(name)
                    .and_then(Value::as_array)
                    .ok_or_else(invalid)?;
                if entries.iter().any(|(index, _)| *index >= list.len()) {
                    return Err(Error("state list update index is out of range".into()));
                }
            }
        }
        let mut candidate = current.clone();
        let fields = candidate.as_object_mut().ok_or_else(invalid)?;
        for (name, change) in &self.changes {
            let field = fields.get_mut(*name).ok_or_else(invalid)?;
            match change {
                StateFieldChange::Set(value) => *field = (*value).clone(),
                StateFieldChange::Update(entries) => {
                    let list = field.as_array_mut().ok_or_else(invalid)?;
                    for (index, value) in entries {
                        list[*index] = (*value).clone();
                    }
                }
            }
        }
        Ok(candidate)
    }
}

impl PreparedContract {
    /// Validate native patch payloads without reading or trusting a current snapshot.
    pub fn prepare_state_patch<'a>(
        &self,
        state: &StateBinding,
        patch: &'a Value,
    ) -> Result<CheckedStatePatch<'a>, Error> {
        self.check_state_patch(state, patch, Form::Native)
    }

    /// Check wire payloads and repeated indices; bounds require the retained snapshot.
    pub fn validate_state_patch_wire(
        &self,
        state: &StateBinding,
        patch: &Value,
    ) -> Result<(), Error> {
        self.check_state_patch(state, patch, Form::Wire).map(drop)
    }

    /// Decode only a wire patch, preserving exact native integers in its changed payloads.
    pub fn state_patch_from_wire(
        &self,
        state: &StateBinding,
        mut patch: Value,
    ) -> Result<Value, Error> {
        self.validate_state_patch_wire(state, &patch)?;
        self.respell(self.state_function(state.apply).params[1].ty, &mut patch)?;
        Ok(patch)
    }

    /// Share full payload validation between native preparation and wire-only queries.
    fn check_state_patch<'a>(
        &self,
        state: &StateBinding,
        patch: &'a Value,
        form: Form,
    ) -> Result<CheckedStatePatch<'a>, Error> {
        self.checked_state(state)?;
        self.validate(
            form,
            self.state_function(state.apply).params[1].ty,
            patch,
            0,
        )?;
        CheckedStatePatch::new(patch)
    }
}

//! Structural checks for the WIT state ABI's cursor, snapshot and field changes.
use crate::{Case, Error, Field, Function, Kind, PreparedContract, Ty, states::invalid};

impl PreparedContract {
    /// Resolve a checked data type to its structural definition.
    pub(crate) fn state_kind(&self, ty: Ty) -> Result<&Kind, Error> {
        match self.resolved(ty) {
            Ty::Ref(id) => Ok(self.kind(id)),
            _ => Err(invalid()),
        }
    }

    /// Require a record and expose its declared ordered fields.
    pub(crate) fn state_record(&self, ty: Ty) -> Result<&[Field], Error> {
        match self.state_kind(ty)? {
            Kind::Record(fields) => Ok(fields),
            _ => Err(invalid()),
        }
    }

    /// Require the callback's exact parameter count.
    pub(crate) fn state_arity(&self, function: &Function, count: usize) -> Result<(), Error> {
        if function.params.len() == count {
            Ok(())
        } else {
            Err(invalid())
        }
    }

    /// Require a `result<ok, err>` with both sides and return them.
    pub(crate) fn state_outcome(&self, function: &Function) -> Result<(Ty, Ty), Error> {
        match self.state_kind(function.result.ok_or_else(invalid)?)? {
            Kind::Result {
                ok: Some(ok),
                err: Some(err),
            } => Ok((*ok, *err)),
            _ => Err(invalid()),
        }
    }

    /// Require the refusal of the state import: `outside`, `cancelled` and a structured `unavailable` failure.
    pub(crate) fn state_refusal(&self, ty: Ty) -> Result<(), Error> {
        let cases = self.state_cases(ty, &["outside", "cancelled", "unavailable"])?;
        if cases[0].ty.is_some() || cases[1].ty.is_some() {
            return Err(invalid());
        }
        let fields = self.state_fields(
            cases[2].ty.ok_or_else(invalid)?,
            &["code", "reason", "message"],
        )?;
        for field in fields {
            self.state_equal(field.ty, Ty::String)?;
        }
        Ok(())
    }

    /// Require structural equality across aliases and independently copied arenas.
    pub(crate) fn state_equal(&self, left: Ty, right: Ty) -> Result<(), Error> {
        if self.same_type(left, right)? {
            Ok(())
        } else {
            Err(invalid())
        }
    }

    /// Require exactly the named fields in ABI order.
    fn state_fields(&self, ty: Ty, names: &[&str]) -> Result<&[Field], Error> {
        let fields = self.state_record(ty)?;
        if fields.len() != names.len() || fields.iter().zip(names).any(|(f, n)| f.name != *n) {
            return Err(invalid());
        }
        Ok(fields)
    }

    /// Require exactly the named variant cases in ABI order.
    pub(crate) fn state_cases(&self, ty: Ty, names: &[&str]) -> Result<&[Case], Error> {
        let Kind::Variant(cases) = self.state_kind(ty)? else {
            return Err(invalid());
        };
        if cases.len() != names.len() || cases.iter().zip(names).any(|(c, n)| c.name != *n) {
            return Err(invalid());
        }
        Ok(cases)
    }

    /// Require an exact owner/revision cursor using lossless 64-bit integers.
    pub(crate) fn state_cursor(&self, ty: Ty) -> Result<(), Error> {
        for field in self.state_fields(ty, &["owner", "revision"])? {
            self.state_equal(field.ty, Ty::U64)?;
        }
        Ok(())
    }

    /// Require an authoritative snapshot of the same cursor and state graph.
    pub(crate) fn state_snapshot(&self, ty: Ty, cursor: Ty, value: Ty) -> Result<(), Error> {
        let fields = self.state_fields(ty, &["cursor", "value"])?;
        self.state_equal(fields[0].ty, cursor)?;
        self.state_equal(fields[1].ty, value)
    }

    /// Require one explicit change variant for each root state field.
    pub(crate) fn state_patch_shape(&self, value: Ty, patch: Ty) -> Result<(), Error> {
        let fields = self.state_record(value)?;
        let changes = self.state_record(patch)?;
        if fields.len() != changes.len() {
            return Err(invalid());
        }
        for (field, change) in fields.iter().zip(changes) {
            if field.name != change.name {
                return Err(invalid());
            }
            if let Ok(Kind::List(element)) = self.state_kind(field.ty) {
                let cases = self.state_cases(change.ty, &["keep", "replace", "update"])?;
                if cases[0].ty.is_some() {
                    return Err(invalid());
                }
                self.state_equal(cases[1].ty.ok_or_else(invalid)?, field.ty)?;
                let Kind::List(entry) = self.state_kind(cases[2].ty.ok_or_else(invalid)?)? else {
                    return Err(invalid());
                };
                let entry = self.state_fields(*entry, &["index", "value"])?;
                self.state_equal(entry[0].ty, Ty::U32)?;
                self.state_equal(entry[1].ty, *element)?;
            } else {
                let cases = self.state_cases(change.ty, &["keep", "set"])?;
                if cases[0].ty.is_some() {
                    return Err(invalid());
                }
                self.state_equal(cases[1].ty.ok_or_else(invalid)?, field.ty)?;
            }
        }
        Ok(())
    }
}

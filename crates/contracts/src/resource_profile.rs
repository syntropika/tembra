//! Resource and byte-stream positions checked for the native capability transport.
//!
//! Profile checks describe shapes only. A handle index never grants authority: the executor
//! must redeem the corresponding typed attachment and check its issuer before lowering it.
//! A byte stream is admitted only as the whole result of an asynchronous freestanding function,
//! exported or imported; its end travels as a host-created attachment, never as data.
use crate::validate::Form;
use crate::{
    Error, Function, FunctionKind, Interface, Item, Kind, PreparedContract, ResourceIdentity, Ty,
};
use serde_json::Value;

const BYTE_STREAM_RESULT: &str =
    "only a whole stream<u8> result of an asynchronous freestanding function is supported";

/// Capability roles of a checked function. `receiver` is the implicit first `self` parameter;
/// `owned_results` marks resource handles anywhere in the result; `stream_result` marks a
/// `stream<u8>` returned as the complete result of an asynchronous freestanding function.
#[derive(Clone, Copy, Debug, Default)]
pub struct ResourceSignature<'a> {
    pub receiver: Option<&'a ResourceIdentity>,
    /// The result contains owned resources, possibly inside WIT containers.
    pub owned_results: bool,
    /// Owned arguments transfer existing claims; implicit self remains a borrow.
    pub owned_arguments: bool,
    pub stream_result: bool,
}

/// The part of a function's signature the resource profile refuses
/// ([`PreparedContract::check_signature`]): a parameter, by its index after the receiver, or the
/// result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignaturePart {
    Parameter(usize),
    Result,
}

/// Why the resource profile refuses a signature, for the rules whose remedy an author applies in
/// the signature itself ([`PreparedContract::check_signature`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignatureReason {
    /// An option of an option, which needs a tagged option codec.
    NestedOption,
    /// A resource of another interface where only the defining interface carries it: in a result.
    ForeignResource,
    /// An owned resource of an interface the world neither defines nor imports, as an argument.
    ForeignArgument,
}

impl SignatureReason {
    /// The reason behind one of the profile's errors, by the message the profile writes for it.
    fn of(error: &Error) -> Option<Self> {
        [
            (NESTED_OPTIONS, Self::NestedOption),
            (FOREIGN_RESOURCE, Self::ForeignResource),
            (FOREIGN_ARGUMENT, Self::ForeignArgument),
        ]
        .into_iter()
        .find_map(|(message, reason)| (error.0 == message).then_some(reason))
    }
}

/// A signature the resource profile refuses: the part the refusal falls on, if one does, why, if
/// the author has a remedy, and the profile's error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignatureRefusal {
    pub part: Option<SignaturePart>,
    pub reason: Option<SignatureReason>,
    pub error: Error,
}

/// The profile's errors that `SignatureReason` names, written and read through these alone.
pub(crate) const NESTED_OPTIONS: &str = "nested options require a tagged option codec";
const FOREIGN_RESOURCE: &str = "resource functions require their defining interface";
const FOREIGN_ARGUMENT: &str = "a foreign owned argument requires its defining Orb import";

impl PreparedContract {
    /// Encode the data part of a capability call. Implicit `self` travels separately as a
    /// host-issued loan; each owned result position names a payload-local attachment index.
    /// This validates shapes only. The caller must validate the attachment and its issuer.
    pub fn to_resource_wire(
        &self,
        slot: u32,
        arguments: bool,
        value: Value,
    ) -> Result<Value, Error> {
        self.resource_wire(Form::Native, slot, arguments, value)
    }

    /// Check the data arguments of a capability call before any attachment is redeemed. Arguments
    /// that do not match the WIT are the inner error, the caller's; a fault of the contract, such
    /// as a slot it does not have, is the outer one.
    pub fn check_resource_arguments(
        &self,
        slot: u32,
        value: &Value,
    ) -> Result<Result<(), Error>, Error> {
        let signature = self.resource_signature(slot)?;
        let function = self.function(self.slots()[slot as usize]);
        let parameters = &function.params[usize::from(signature.receiver.is_some())..];
        let Some(values) = value.as_array() else {
            return Ok(Err(Error("WIT arguments must be an array".into())));
        };
        if values.len() != parameters.len() {
            return Ok(Err(Error(format!(
                "{}: expected {} data arguments",
                function.name,
                parameters.len()
            ))));
        }
        Ok(parameters
            .iter()
            .zip(values)
            .try_for_each(|(parameter, value)| {
                self.validate_capabilities(Form::Native, parameter.ty, value)
            }))
    }

    /// Decode the data part of a capability call, preserving exact 64-bit data values.
    pub fn from_resource_wire(
        &self,
        slot: u32,
        arguments: bool,
        value: Value,
    ) -> Result<Value, Error> {
        self.resource_wire(Form::Wire, slot, arguments, value)
    }

    fn resource_wire(
        &self,
        form: Form,
        slot: u32,
        arguments: bool,
        mut value: Value,
    ) -> Result<Value, Error> {
        let signature = self.resource_signature(slot)?;
        let function = self.function(self.slots()[slot as usize]);
        if arguments {
            let parameters = &function.params[usize::from(signature.receiver.is_some())..];
            let values = value
                .as_array_mut()
                .ok_or_else(|| Error("WIT arguments must be an array".into()))?;
            if values.len() != parameters.len() {
                return Err(Error(format!(
                    "{}: expected {} data arguments",
                    function.name,
                    parameters.len()
                )));
            }
            for (parameter, value) in parameters.iter().zip(values) {
                self.validate_capabilities(form, parameter.ty, value)?;
                self.respell(parameter.ty, value)?;
            }
        } else if signature.stream_result {
            // The result's data names its one payload attachment.
            self.validate(form, Ty::U32, &value, 0)?;
        } else {
            match function.result {
                Some(ty) => self.validate_capabilities(form, ty, &value)?,
                None => self.check_result(form, function, &value)?,
            }
            if let Some(result) = function.result {
                self.respell(result, &mut value)?;
            }
        }
        Ok(value)
    }

    /// Check exports for owned argument and result containers, implicit method receiver
    /// borrows and whole byte-stream results of asynchronous freestanding functions.
    ///
    /// Futures, other stream elements, nested or argument streams and
    /// foreign-defined result resources need additional transfer rules and are refused. The
    /// incoming HTTP handler remains outside this transport, served through its host-local WASI
    /// adapter.
    pub fn check_resource_profile(&self) -> Result<(), Error> {
        for entry in &self.model().exports {
            if crate::lower::is_ingress(entry) {
                continue;
            }
            if let Item::Interface(interface) = &entry.item {
                self.resource_interface(interface)?;
            }
        }
        Ok(())
    }

    /// Check one selected Orb import; host WASI resources use their own standard transport.
    ///
    /// A checked reference view is a host-local reference capability, not a provider-owned
    /// resource: it needs no capability transport, and the role check already admitted its
    /// method data, so it passes as for the data profiles.
    pub fn check_import_resource_profile(&self, binding: &str) -> Result<(), Error> {
        if self.references().contains_key(binding) {
            return Ok(());
        }
        let entry = self
            .model()
            .imports
            .iter()
            .find(|entry| entry.key == binding)
            .ok_or_else(|| Error(format!("unknown WIT import {binding}")))?;
        let Item::Interface(interface) = &entry.item else {
            return Err(Error("Orb import must be an interface".into()));
        };
        self.resource_interface(interface)
    }

    /// Inspect a bound function after validating the complete resource shape it uses.
    ///
    /// This does not open an execution path or admit a capability. Data-only transports must
    /// still use `check_value_profile` before installation.
    pub fn resource_signature(&self, slot: u32) -> Result<ResourceSignature<'_>, Error> {
        self.signature_parts(slot).map_err(|(_, error)| error)
    }

    /// Check a bound function as `resource_signature` does, and say which part of it the profile
    /// refuses: a parameter, by its index after the receiver, or the result; none for a fault of
    /// the function itself, its kind or its receiver; and why, for a rule with a remedy. The
    /// `#[tembra::orb]` macro puts its error on that part, with the remedy.
    pub fn check_signature(&self, slot: u32) -> Result<(), SignatureRefusal> {
        self.signature_parts(slot)
            .map(drop)
            .map_err(|(part, error)| SignatureRefusal {
                part,
                reason: SignatureReason::of(&error),
                error,
            })
    }

    fn signature_parts(
        &self,
        slot: u32,
    ) -> Result<ResourceSignature<'_>, (Option<SignaturePart>, Error)> {
        let slot = *self
            .slots()
            .get(slot as usize)
            .ok_or_else(|| (None, Error("unknown WIT method slot".into())))?;
        let Item::Interface(interface) = &self.side(slot.exports)[slot.entry as usize].item else {
            unreachable!("slots address interface functions")
        };
        self.function_parts(interface, self.function(slot))
    }

    fn resource_interface(&self, interface: &Interface) -> Result<(), Error> {
        for resource in interface.resources.values() {
            let identity = self
                .resource_identity(Ty::Ref(*resource))
                .ok_or_else(|| Error("invalid resource binding".into()))?;
            if interface.contract.is_none()
                || identity.interface.is_none()
                || identity.name.is_none()
            {
                return Err(Error(
                    "an anonymous resource has no portable type identity".into(),
                ));
            }
        }
        for function in &interface.functions {
            self.resource_function(interface, function)?;
        }
        Ok(())
    }

    fn resource_function(
        &self,
        interface: &Interface,
        function: &Function,
    ) -> Result<ResourceSignature<'_>, Error> {
        self.function_parts(interface, function)
            .map_err(|(_, error)| error)
    }

    /// Check a function's kind and receiver, then each parameter, then the result, and say which
    /// part a refusal falls on.
    fn function_parts(
        &self,
        interface: &Interface,
        function: &Function,
    ) -> Result<ResourceSignature<'_>, (Option<SignaturePart>, Error)> {
        let mut signature = ResourceSignature {
            receiver: self
                .receiver(interface, function)
                .map_err(|error| (None, error))?,
            ..ResourceSignature::default()
        };
        for (index, parameter) in function
            .params
            .iter()
            .skip(usize::from(signature.receiver.is_some()))
            .enumerate()
        {
            signature.owned_arguments |= self
                .resource_value_type(interface, parameter.ty, 0, true)
                .map_err(|error| (Some(SignaturePart::Parameter(index)), error))?;
        }
        (signature.owned_results, signature.stream_result) = self
            .result_profile(interface, function)
            .map_err(|error| (Some(SignaturePart::Result), error))?;
        Ok(signature)
    }

    /// The resource a method borrows as `self`, once the function's kind and its resource are
    /// checked.
    fn receiver(
        &self,
        interface: &Interface,
        function: &Function,
    ) -> Result<Option<&ResourceIdentity>, Error> {
        let mut receiver = None;
        match function.kind {
            FunctionKind::Method(resource) | FunctionKind::AsyncMethod(resource) => {
                receiver = Some(self.defined_resource(interface, resource)?);
                let Some(first) = function.params.first() else {
                    return Err(Error(
                        "resource method requires its implicit self borrow".into(),
                    ));
                };
                let Ty::Ref(ty) = self.resolved(first.ty) else {
                    return Err(Error("resource method self must be a borrow".into()));
                };
                let Kind::Borrow(borrowed) = self.kind(ty) else {
                    return Err(Error("resource method self must be a borrow".into()));
                };
                if self.resolved(Ty::Ref(*borrowed)) != self.resolved(Ty::Ref(resource)) {
                    return Err(Error(
                        "resource method self refers to another resource".into(),
                    ));
                }
            }
            FunctionKind::Constructor(resource)
            | FunctionKind::Static(resource)
            | FunctionKind::AsyncStatic(resource) => {
                self.defined_resource(interface, resource)?;
            }
            FunctionKind::Freestanding | FunctionKind::AsyncFreestanding => {}
            _ => {
                return Err(Error(
                    "resource getters and setters need an execution adapter".into(),
                ));
            }
        }
        Ok(receiver)
    }

    /// Whether a function's result holds owned resources, and whether it is a whole byte stream.
    fn result_profile(
        &self,
        interface: &Interface,
        function: &Function,
    ) -> Result<(bool, bool), Error> {
        let mut owned_results = false;
        let mut stream_result = false;
        if let Some(result) = function.result {
            if self.byte_stream(result) {
                if !matches!(function.kind, FunctionKind::AsyncFreestanding) {
                    return Err(Error(BYTE_STREAM_RESULT.into()));
                }
                stream_result = true;
            } else if let Ty::Ref(ty) = self.resolved(result)
                && let Kind::Own(resource) = self.kind(ty)
            {
                self.defined_resource(interface, *resource)?;
                owned_results = true;
                if let FunctionKind::Constructor(declared) = function.kind
                    && self.resolved(Ty::Ref(declared)) != self.resolved(Ty::Ref(*resource))
                {
                    return Err(Error("constructor returns another resource type".into()));
                }
            } else {
                owned_results = self.resource_value_type(interface, result, 0, false)?;
            }
        }
        if matches!(function.kind, FunctionKind::Constructor(_))
            && !function.result.is_some_and(|result| matches!(self.resolved(result), Ty::Ref(id) if matches!(self.kind(id), Kind::Own(_))))
        {
            return Err(Error(
                "resource constructor must return its owned resource".into(),
            ));
        }
        Ok((owned_results, stream_result))
    }

    /// Validate a capability value recursively, while preserving nominal resource identity.
    fn resource_value_type(
        &self,
        interface: &Interface,
        ty: Ty,
        depth: usize,
        arguments: bool,
    ) -> Result<bool, Error> {
        if depth > crate::model::MAX_DEPTH {
            return Err(Error("WIT value nesting exceeds its limit".into()));
        }
        let Ty::Ref(id) = ty else {
            self.supported(ty, depth)?;
            return Ok(false);
        };
        match self.kind(id) {
            Kind::Own(resource) => {
                if arguments {
                    let identity = self
                        .resource_identity(Ty::Ref(*resource))
                        .ok_or_else(|| Error("invalid argument resource".into()))?;
                    let (Some(owner), Some(_)) = (&identity.interface, &identity.name) else {
                        return Err(Error(
                            "an anonymous resource has no portable type identity".into(),
                        ));
                    };
                    if owner.starts_with("wasi:") {
                        return Err(Error("WASI handles cannot transfer between Orbs".into()));
                    }
                    let imported = self.model().imports.iter().any(|entry| {
                        matches!(&entry.item, Item::Interface(import)
                            if import.contract.as_ref() == Some(owner))
                    });
                    if interface.contract.as_ref() != Some(owner) && !imported {
                        return Err(Error(FOREIGN_ARGUMENT.into()));
                    }
                } else {
                    self.defined_resource(interface, *resource)?;
                }
                Ok(true)
            }
            Kind::Stream(_) => Err(Error(BYTE_STREAM_RESULT.into())),
            Kind::Alias(inner) | Kind::List(inner) => {
                self.resource_value_type(interface, *inner, depth + 1, arguments)
            }
            Kind::Option(inner) => {
                if let Ty::Ref(id) = self.resolved(*inner)
                    && matches!(self.kind(id), Kind::Option(_))
                {
                    return Err(Error(NESTED_OPTIONS.into()));
                }
                self.resource_value_type(interface, *inner, depth + 1, arguments)
            }
            Kind::Record(fields) => fields.iter().try_fold(false, |found, field| {
                self.resource_value_type(interface, field.ty, depth + 1, arguments)
                    .map(|next| found || next)
            }),
            Kind::Tuple(types) => types.iter().try_fold(false, |found, ty| {
                self.resource_value_type(interface, *ty, depth + 1, arguments)
                    .map(|next| found || next)
            }),
            Kind::Variant(cases) => {
                cases
                    .iter()
                    .filter_map(|case| case.ty)
                    .try_fold(false, |found, ty| {
                        self.resource_value_type(interface, ty, depth + 1, arguments)
                            .map(|next| found || next)
                    })
            }
            Kind::Result { ok, err } => {
                [*ok, *err]
                    .into_iter()
                    .flatten()
                    .try_fold(false, |found, ty| {
                        self.resource_value_type(interface, ty, depth + 1, arguments)
                            .map(|next| found || next)
                    })
            }
            _ => self.supported(ty, depth).map(|()| false),
        }
    }

    /// Rewrite each owned-result index through its exact WIT resource identity.
    ///
    /// Shapes and all data leaves are checked before the first callback. The caller must redeem
    /// every attachment exactly once and reject unused attachments; numbers alone confer no
    /// authority. Callback failure may partially rewrite `value`, which must then be discarded.
    pub fn map_owned_result(
        &self,
        slot: u32,
        value: &mut Value,
        mut map: impl FnMut(&ResourceIdentity, u32) -> Result<u32, Error>,
    ) -> Result<(), Error> {
        self.resource_signature(slot)?;
        let function = self.function(self.slots()[slot as usize]);
        if let Some(ty) = function.result {
            self.validate_capabilities(Form::Native, ty, value)?;
            self.map_owned(ty, value, &mut map)?;
        } else {
            self.check_result(Form::Native, function, value)?;
        }
        Ok(())
    }

    /// Rewrite moved-argument indices after checking the complete tuple, before any move is redeemed.
    pub fn map_owned_arguments(
        &self,
        slot: u32,
        value: &mut Value,
        mut map: impl FnMut(&ResourceIdentity, u32) -> Result<u32, Error>,
    ) -> Result<(), Error> {
        let signature = self.resource_signature(slot)?;
        let function = self.function(self.slots()[slot as usize]);
        let parameters = &function.params[usize::from(signature.receiver.is_some())..];
        let values = value
            .as_array_mut()
            .filter(|values| values.len() == parameters.len())
            .ok_or_else(|| Error("WIT argument tuple differs".into()))?;
        for (parameter, value) in parameters.iter().zip(values.iter()) {
            self.validate_capabilities(Form::Native, parameter.ty, value)?;
        }
        for (parameter, value) in parameters.iter().zip(values) {
            self.map_owned(parameter.ty, value, &mut map)?;
        }
        Ok(())
    }

    fn map_owned(
        &self,
        ty: Ty,
        value: &mut Value,
        map: &mut impl FnMut(&ResourceIdentity, u32) -> Result<u32, Error>,
    ) -> Result<(), Error> {
        let Ty::Ref(id) = ty else {
            return Ok(());
        };
        match self.kind(id) {
            Kind::Own(resource) => {
                let identity = self
                    .resource_identity(Ty::Ref(*resource))
                    .ok_or_else(|| Error("invalid resource identity".into()))?;
                let index = value
                    .as_u64()
                    .and_then(|index| u32::try_from(index).ok())
                    .ok_or_else(|| Error("resource index must be u32".into()))?;
                *value = Value::from(map(identity, index)?);
            }
            Kind::Alias(inner) => self.map_owned(*inner, value, map)?,
            Kind::Option(inner) if !value.is_null() => self.map_owned(*inner, value, map)?,
            Kind::List(inner) => {
                for value in value.as_array_mut().expect("checked list") {
                    self.map_owned(*inner, value, map)?;
                }
            }
            Kind::Record(fields) => {
                for (field, spelling) in fields.iter().zip(self.spellings(id)) {
                    self.map_owned(
                        field.ty,
                        value.get_mut(&**spelling).expect("checked field"),
                        map,
                    )?;
                }
            }
            Kind::Tuple(types) => {
                for (ty, value) in types
                    .iter()
                    .zip(value.as_array_mut().expect("checked tuple"))
                {
                    self.map_owned(*ty, value, map)?;
                }
            }
            Kind::Variant(cases) => {
                let ty = cases
                    .iter()
                    .find(|case| value["tag"] == case.name)
                    .expect("checked case")
                    .ty;
                if let Some(ty) = ty {
                    self.map_owned(ty, &mut value["val"], map)?;
                }
            }
            Kind::Result { ok, err } => {
                let ty = if value["tag"] == "ok" { *ok } else { *err };
                if let Some(ty) = ty {
                    self.map_owned(ty, &mut value["val"], map)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Whether `ty` is exactly `stream<u8>`.
    pub(crate) fn byte_stream(&self, ty: Ty) -> bool {
        matches!(self.resolved(ty), Ty::Ref(id) if matches!(
            self.kind(id),
            Kind::Stream(Some(element)) if self.resolved(*element) == Ty::U8
        ))
    }

    /// Resource functions and results must use the defining interface, not an imported alias.
    fn defined_resource(
        &self,
        interface: &Interface,
        resource: u32,
    ) -> Result<&ResourceIdentity, Error> {
        let identity = self
            .resource_identity(Ty::Ref(resource))
            .ok_or_else(|| Error("function does not refer to a resource".into()))?;
        let (Some(owner), Some(name)) = (&identity.interface, &identity.name) else {
            return Err(Error(
                "an anonymous resource has no portable type identity".into(),
            ));
        };
        if interface.contract.as_ref() != Some(owner)
            || interface.resources.get(name).is_none_or(|declared| {
                self.resolved(Ty::Ref(*declared)) != self.resolved(Ty::Ref(resource))
            })
        {
            return Err(Error(FOREIGN_RESOURCE.into()));
        }
        Ok(identity)
    }
}

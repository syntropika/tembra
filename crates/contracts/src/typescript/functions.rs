use super::{
    binding_name, capitalize, quoted,
    resources::{Resources, target},
    types::Types,
};
use crate::{
    Error, Field, Function, FunctionKind, PreparedContract, RESERVED_MEMBERS, javascript_name,
};
use std::collections::BTreeSet;

const CLIENT_MEMBERS: &[&str] = &["reference", "resourceType"];

const RESERVED_PARAMETERS: &[&str] = &[
    "arguments",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "eval",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
    "context",
];

/// Render service methods and collect instance methods on their resource wrappers.
pub(super) fn render_functions(
    contract: &PreparedContract,
    functions: &[Function],
    identity: &str,
    service: &str,
    resources: &mut Resources,
    types: &mut Types<'_>,
) -> Result<(String, String), Error> {
    let mut signatures = String::new();
    let mut members = String::new();
    let mut used = BTreeSet::new();
    let mut functions = functions.iter().collect::<Vec<_>>();
    functions.sort_unstable_by_key(|function| &function.name);
    for function in functions {
        let resource = function.kind.resource().map(|id| target(contract, id));
        let resource = resource
            .map(|id| {
                resources.definitions.get_mut(&id).ok_or_else(|| {
                    Error(format!(
                        "{identity}: resource function has no defining resource"
                    ))
                })
            })
            .transpose()?;
        let method = method_name(
            function,
            resource.as_ref().map(|resource| resource.name.as_str()),
        );
        let receiver = resource.filter(|_| has_receiver(function.kind));
        let scope = receiver
            .as_ref()
            .map_or(service, |resource| resource.name.as_str());
        let reserved = |name| crate::reserved_member(name) || CLIENT_MEMBERS.contains(&name);
        if reserved(&function.name) || reserved(&method) {
            let reserved = [RESERVED_MEMBERS.as_slice(), CLIENT_MEMBERS]
                .concat()
                .join(", ");
            return Err(Error(format!(
                "{identity}: {} collides with a member every client has ({reserved})",
                function.name
            )));
        }
        if !used.insert((scope.to_owned(), method.clone())) {
            return Err(Error(format!(
                "{identity}: generated method collision: {scope}.{method}"
            )));
        }
        let params = parameters(function);
        let mut taken = BTreeSet::new();
        let mut arguments = Vec::new();
        for param in params {
            let mut name = binding_name(&param.name);
            while RESERVED_PARAMETERS.contains(&name.as_str()) || !taken.insert(name.clone()) {
                name.push('_');
            }
            arguments.push(format!("{name}: {}", types.render(param.ty)?));
        }
        arguments.push("context?: Context".into());
        let result = function
            .result
            .map(|ty| types.render(ty))
            .transpose()?
            .unwrap_or_else(|| "void".into());
        let key = if method == "new" {
            quoted(&method)
        } else {
            method.clone()
        };
        let signature = format!("  {key}({}): Promise<{result}>;\n", arguments.join(", "));
        if let Some(resource) = receiver {
            resource.methods.push(signature);
        } else {
            signatures.push_str(&signature);
            members.push_str(&format!(
                "    {method}: (...args) => calls.call<{result}>({}, sent(args, {})),\n",
                quoted(&function.name),
                params.len(),
            ));
        }
    }
    Ok((signatures, members))
}

/// A resource method receives its own handle separately from the public argument list.
fn has_receiver(kind: FunctionKind) -> bool {
    matches!(kind, FunctionKind::Method(_) | FunctionKind::AsyncMethod(_))
}

/// Select the parameters a host supplies to the method.
pub(super) fn parameters(function: &Function) -> &[Field] {
    &function.params[usize::from(has_receiver(function.kind))..]
}

/// Spell a freestanding function or a resource operation in its client scope.
fn method_name(function: &Function, resource: Option<&str>) -> String {
    let Some(resource) = resource else {
        return javascript_name(&function.name);
    };
    let member = function.name.rsplit('.').next().expect("a function name");
    match function.kind {
        FunctionKind::Constructor(_) => format!("new{resource}"),
        kind if has_receiver(kind) => binding_name(member),
        _ => format!(
            "{}{}{}",
            resource[..1].to_ascii_lowercase(),
            &resource[1..],
            capitalize(&binding_name(member))
        ),
    }
}

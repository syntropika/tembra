//! Typed TypeScript host clients for a resolved WIT world.
mod functions;
mod resources;
mod types;

use crate::{Contract, Error, Interface, Item, Ty, javascript_name};
use functions::{parameters, render_functions};
use resources::resources;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use types::Types;

const OWN_TYPES: &[&str] = &[
    "AcquisitionOptions",
    "AsyncIterableIterator",
    "Uint8Array",
    "Context",
    "DynamicReference",
    "Promise",
    "ReferenceBase",
    "StatefulReference",
    "WitResource",
    "WitClientSchema",
];

impl Contract {
    /// Write one typed host client for each callable interface and return its path in file order.
    /// The source label identifies the WIT entry in generated comments.
    pub fn write_typescript_clients(
        &self,
        out: &Path,
        source: &str,
    ) -> Result<Vec<PathBuf>, Error> {
        let signatures = self.client_signatures()?;
        let description = self.describe();
        let names = self
            .named_types()
            .into_iter()
            .map(|name| (name.id, name))
            .collect();
        let source = source.replace(['\n', '\r', '\u{2028}', '\u{2029}'], " ");
        let mut modules = BTreeMap::new();
        for (index, entry) in self.model().exports.iter().enumerate() {
            let Item::Interface(interface) = &entry.item else {
                continue;
            };
            let Some(identity) = interface.contract.as_deref() else {
                continue;
            };
            if !interface.callable()
                || identity == crate::HTTP_HANDLER
                || crate::guest::reserved(identity)
                || self.state_callback(identity)
            {
                continue;
            }
            let stem = identity
                .split('@')
                .next()
                .unwrap_or(identity)
                .replace([':', '/'], "-");
            let file = out.join(format!("{stem}.ts"));
            if modules.contains_key(&file) {
                return Err(Error(format!(
                    "{identity} and another exported interface share the module {}",
                    file.display()
                )));
            }
            let schema = Schema {
                identity,
                signature: signatures.get(identity).map(String::as_str),
                resources: &interface.resources,
                functions: &description["exports"][index]["functions"],
                state: self
                    .states()
                    .get(identity)
                    .map(|state| self.state_value(state))
                    .transpose()?,
                types: &description["types"],
                javascript_names: &description["javascriptNames"],
                imports: self
                    .model()
                    .imports
                    .iter()
                    .map(|entry| Import {
                        binding: &entry.key,
                        contract: match &entry.item {
                            Item::Interface(interface) => interface.contract.as_deref(),
                            _ => None,
                        },
                    })
                    .collect(),
            };
            modules.insert(
                file,
                render_module(self, &names, interface, schema, &source)?,
            );
        }
        if modules.is_empty() {
            return Err(Error(format!(
                "{source} exports no interface a host can call"
            )));
        }
        std::fs::create_dir_all(out)
            .map_err(|error| Error(format!("creating {}: {error}", out.display())))?;
        for (file, contents) in &modules {
            crate::module_contract::write_if_changed(file, contents)?;
        }
        Ok(modules.into_keys().collect())
    }
}

/// The runtime schema retains the same describe graph and ABI digest as the provider.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Schema<'a> {
    identity: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature: Option<&'a str>,
    resources: &'a BTreeMap<String, u32>,
    functions: &'a Value,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "state_type")]
    state: Option<Ty>,
    types: &'a Value,
    javascript_names: &'a Value,
    imports: Vec<Import<'a>>,
}

/// Write a state reference using the same graph identities as function results.
fn state_type<S: serde::Serializer>(ty: &Option<Ty>, serializer: S) -> Result<S::Ok, S::Error> {
    ty.map(crate::describe::describe_ty).serialize(serializer)
}

/// The import binding and optional interface identity used by the runtime schema.
#[derive(Serialize)]
struct Import<'a> {
    binding: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    contract: Option<&'a str>,
}

/// Render the service, its resource wrappers and the runtime schema together.
fn render_module(
    contract: &Contract,
    names: &BTreeMap<u32, crate::authoring::TypeName<'_>>,
    interface: &Interface,
    schema: Schema<'_>,
    source: &str,
) -> Result<String, Error> {
    let identity = schema.identity;
    let interface_name = interface
        .name
        .as_deref()
        .ok_or_else(|| Error(format!("{identity} is not a versioned interface identity")))?;
    let mut service = capitalize(&javascript_name(interface_name));
    let mut occupied = OWN_TYPES
        .iter()
        .map(|name| (*name).to_owned())
        .collect::<BTreeSet<_>>();
    if occupied.contains(&service) {
        service.push('_');
    }
    occupied.insert(service.clone());

    let mut resources = resources(contract, &interface.resources, identity, &mut occupied)?;
    let roots = interface
        .functions
        .iter()
        .flat_map(|function| {
            parameters(function)
                .iter()
                .map(|param| param.ty)
                .chain(function.result)
        })
        .chain(schema.state);
    let resource_types = resources
        .definitions
        .iter()
        .map(|(id, resource)| (*id, resource.name.clone()))
        .collect();
    let mut types = Types::new(contract, identity, names, &occupied, roots, resource_types)?;
    let (signatures, members) = render_functions(
        contract,
        interface.functions.as_slice(),
        identity,
        &service,
        &mut resources,
        &mut types,
    )?;

    let (reference_import, reference_type, type_argument) = match schema.state {
        Some(ty) => {
            let state = types.render(ty)?;
            (
                "StatefulReference",
                format!("StatefulReference<{state}>"),
                format!("<{state}>"),
            )
        }
        None => ("ReferenceBase", "ReferenceBase".into(), String::new()),
    };
    let mut declarations = types.declarations()?;
    for resource in resources.definitions.values() {
        declarations.push_str(&format!(
            "/** An owned WIT resource. Release it when its work ends. */\nexport interface {} extends WitResource {{\n  readonly resourceType: {};\n{}}}\n\n",
            resource.name, quoted(&resource.nominal), resource.methods.concat(),
        ));
    }
    declarations.push_str(&resources.aliases.concat());
    let resource_import = if resources.definitions.is_empty() {
        ""
    } else {
        "  WitResource,\n"
    };
    let schema = serde_json::to_string(&schema).expect("a serializable client schema");
    let identity_literal = quoted(identity);
    Ok(format!(
        r#"// Generated by Tembra. Regenerate this file instead of editing it.
// Typed host client for {identity} ({source}).
import {{ witClient }} from "@syntropika/tembra-sdk";
import type {{
  AcquisitionOptions,
  Context,
  DynamicReference,
  {reference_import},
{resource_import}  WitClientSchema,
}} from "@syntropika/tembra-sdk";

/** The interface identity; an Orb's service is named `<orb>::<identity>`. */
export const IDENTITY = {identity_literal};

{declarations}const schema = {schema} satisfies WitClientSchema;

/** One object's `{identity}`, with the values a host sends and receives. */
export interface {service} {{
  /** The acquired reference. Release it when its work ends. */
  readonly reference: {reference_type};
{signatures}}}

/** Acquire the service of `orb` under `key` through a `Host` or a `Context`. */
export async function get(
  scope: {{
    get(
      service: string,
      key: string | readonly string[],
      options?: AcquisitionOptions,
    ): Promise<DynamicReference>;
  }},
  address: {{ orb: string; key: string | readonly string[] }},
  options?: AcquisitionOptions,
): Promise<{service}> {{
  const reference = await scope.get(`${{address.orb}}::${{IDENTITY}}`, address.key, options);
  let calls;
  try {{ calls = witClient{type_argument}(reference, schema); }}
  catch (error) {{ reference.release(); throw error; }}
  const client: {service} = {{
    reference: calls.reference,
{members}  }};
  return client;
}}

/** The arguments a call sends: a trailing context given as `undefined` is not one of them. */
function sent(args: readonly unknown[], count: number): readonly unknown[] {{
  return args.length === count + 1 && args[count] === undefined ? args.slice(0, count) : args;
}}
"#
    ))
}

/// Spell a WIT identifier the same way as the JavaScript resource bindings.
fn binding_name(name: &str) -> String {
    name.split('-')
        .enumerate()
        .map(|(index, word)| {
            let word = word.to_ascii_lowercase();
            if index > 0 { capitalize(&word) } else { word }
        })
        .collect()
}

/// Capitalize the first letter of an ASCII binding name.
fn capitalize(name: &str) -> String {
    let mut name = name.to_owned();
    if let Some(first) = name.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    name
}

/// Render a WIT name as a JavaScript string literal.
fn quoted(text: &str) -> String {
    serde_json::to_string(text).expect("a serializable string")
}

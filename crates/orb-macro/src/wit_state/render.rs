//! Render named state definitions and their explicit patch protocol.
use super::{Case, Field, NodeKind, Schema, Ty};
use crate::wit;

impl Schema {
    /// Spell a resolved value as a WIT type within this state's interface.
    fn spelling(&self, ty: &Ty) -> String {
        match ty {
            Ty::Primitive(name) => match name.as_str() {
                "i8" => "s8",
                "i16" => "s16",
                "i32" => "s32",
                "i64" => "s64",
                "f32" => "f32",
                "f64" => "f64",
                name => name,
            }
            .into(),
            Ty::String => "string".into(),
            Ty::List(inner) => format!("list<{}>", self.spelling(inner)),
            Ty::Option(inner) => format!("option<{}>", self.spelling(inner)),
            Ty::Tuple(items) => format!(
                "tuple<{}>",
                items
                    .iter()
                    .map(|ty| self.spelling(ty))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Ty::Result(ok, err) => match (ok, err) {
                (None, None) => "result".into(),
                (Some(ok), None) => format!("result<{}>", self.spelling(ok)),
                (None, Some(err)) => format!("result<_, {}>", self.spelling(err)),
                (Some(ok), Some(err)) => {
                    format!("result<{}, {}>", self.spelling(ok), self.spelling(err))
                }
            },
            Ty::Named(id) => wit::escaped(self.name(*id)),
            Ty::Consumed(index) => wit::escaped(self.consumed_name(*index)),
        }
    }

    /// Render the state import and its initialization export.
    pub(crate) fn wit(&self) -> String {
        let binding = self.binding_name();
        let init = self.init_name();
        let root = wit::escaped(self.name(0));
        let cursor = self.helper("cursor");
        let snapshot = self.helper("snapshot");
        let patch = self.helper("patch");
        let commit = self.helper("commit");
        let failure = self.helper("failure");
        let refusal = self.helper("refusal");
        let initial_refusal = self.initial_refusal();
        let mut text = format!("\ninterface {binding} {{\n");

        // Join types from the same interface in first-use order.
        let mut interfaces: Vec<(String, Vec<String>)> = Vec::new();
        let borrowed = self
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(id, node)| {
                Some((
                    wit::escaped(node.owner.as_deref()?),
                    wit::kebab(&node.ident),
                    self.name(id),
                ))
            })
            .chain(self.consumed.iter().enumerate().map(|(index, consumed)| {
                (
                    consumed.identity.clone(),
                    consumed.name.clone(),
                    self.consumed_name(index),
                )
            }));
        for (interface, source, local) in borrowed {
            let named = if source == local {
                wit::escaped(local)
            } else {
                format!("{} as {}", wit::escaped(&source), wit::escaped(local))
            };
            match interfaces
                .iter_mut()
                .find(|(identity, _)| *identity == interface)
            {
                Some((_, names)) => names.push(named),
                None => interfaces.push((interface, vec![named])),
            }
        }
        for (interface, names) in interfaces {
            text.push_str(&format!("  use {interface}.{{{}}};\n", names.join(", ")));
        }
        for (id, node) in self
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.owner.is_none())
        {
            let name = wit::escaped(self.name(id));
            match &node.kind {
                NodeKind::Record(fields) => text.push_str(&self.record(&name, fields)),
                NodeKind::Enum(cases)
                    if cases.iter().all(|(_, case)| matches!(case, Case::None)) =>
                {
                    let cases = cases
                        .iter()
                        .map(|(ident, _)| wit::escaped(&wit::kebab(ident)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    text.push_str(&format!("  enum {name} {{ {cases} }}\n"));
                }
                NodeKind::Enum(cases) => {
                    for (case, payload) in cases {
                        if let Case::Fields(fields) = payload {
                            text.push_str(
                                &self.record(&wit::escaped(&self.case_name(id, case)), fields),
                            );
                        }
                    }

                    text.push_str(&format!("  variant {name} {{\n"));
                    for (case, payload) in cases {
                        let case_name = wit::escaped(&wit::kebab(case));
                        let payload = match payload {
                            Case::None => String::new(),
                            Case::Value(ty) => format!("({})", self.spelling(ty)),
                            Case::Fields(_) => {
                                format!("({})", wit::escaped(&self.case_name(id, case)))
                            }
                        };
                        text.push_str(&format!("    {case_name}{payload},\n"));
                    }
                    text.push_str("  }\n");
                }
            }
        }

        text.push_str(&format!(
            "  record {cursor} {{ owner: u64, revision: u64 }}\n  record {snapshot} {{ cursor: {cursor}, value: {root} }}\n"
        ));
        for field in &self.fields {
            let name = wit::kebab(&field.ident);
            let change = format!("{name}-change");
            let change = self.helper(&change);
            let ty = self.spelling(&field.ty);
            match &field.ty {
                Ty::List(inner) => {
                    let entry = format!("{name}-entry");
                    let entry = self.helper(&entry);
                    text.push_str(&format!(
                        "  record {entry} {{ index: u32, value: {} }}\n  variant {change} {{ keep, replace({ty}), update(list<{entry}>) }}\n",
                        self.spelling(inner),
                    ));
                }
                _ => {
                    text.push_str(&format!("  variant {change} {{ keep, set({ty}) }}\n"));
                }
            }
        }

        text.push_str(&format!("  record {patch} {{\n"));
        for field in &self.fields {
            let name = wit::kebab(&field.ident);
            text.push_str(&format!(
                "    {}: {},\n",
                wit::escaped(&name),
                self.helper(&format!("{name}-change"))
            ));
        }
        text.push_str(&format!(
            "  }}
  variant {commit} {{ stored({cursor}), retained({snapshot}) }}
  record {failure} {{ code: string, reason: string, message: string }}
  variant {refusal} {{ outside, cancelled, unavailable({failure}) }}
  current: func() -> result<{cursor}, {refusal}>;
  read: func() -> result<{snapshot}, {refusal}>;
  apply: func(expected: {cursor}, change: {patch}) -> result<{commit}, {refusal}>;
}}
interface {init} {{
  use {binding}.{{{root}}};
  variant {initial_refusal} {{ value(string), rule(string) }}
  initial: func() -> result<{root}, {initial_refusal}>;
  validate: func(value: {root}) -> result<_, string>;
}}
"
        ));
        text
    }

    /// Select generated state types that need an additional PartialEq derive.
    pub(crate) fn attributes(&self, package: &str) -> Vec<String> {
        self.nodes
            .iter()
            .enumerate()
            .flat_map(|(id, node)| {
                if matches!(
                    &node.kind,
                    NodeKind::Enum(cases) if cases.iter().all(|(_, case)| matches!(case, Case::None))
                ) {
                    return Vec::new();
                }

                let (owner, name) = match &node.owner {
                    Some(owner) => (super::identity(package, owner), wit::kebab(&node.ident)),
                    None => (self.binding_identity(package), self.name(id).to_owned()),
                };
                let mut attributes = vec![format!("{owner}/{name}")];
                if let NodeKind::Enum(cases) = &node.kind {
                    for (case, payload) in cases {
                        if matches!(payload, Case::Fields(_)) {
                            let name = self.case_name(id, case);
                            attributes.push(format!("{owner}/{name}"));
                        }
                    }
                }
                attributes
            })
            .collect()
    }

    /// Render one named record without changing its field order.
    fn record(&self, name: &str, fields: &[Field]) -> String {
        let mut text = format!("  record {name} {{\n");
        for field in fields {
            text.push_str(&format!(
                "    {}: {},\n",
                wit::escaped(&wit::kebab(&field.ident)),
                self.spelling(&field.ty),
            ));
        }
        text.push_str("  }\n");
        text
    }
}

//! Render copied state definitions and their explicit patch protocol.
use super::{Case, Field, NodeKind, Schema, Ty};
use crate::wit;

impl Schema {
    /// Spell a resolved value as a WIT type within this state's interface.
    fn spelling(ty: &Ty) -> String {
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
            Ty::List(inner) => format!("list<{}>", Self::spelling(inner)),
            Ty::Option(inner) => format!("option<{}>", Self::spelling(inner)),
            Ty::Tuple(items) => format!(
                "tuple<{}>",
                items
                    .iter()
                    .map(Self::spelling)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Ty::Result(ok, err) => match (ok, err) {
                (None, None) => "result".into(),
                (Some(ok), None) => format!("result<{}>", Self::spelling(ok)),
                (None, Some(err)) => format!("result<_, {}>", Self::spelling(err)),
                (Some(ok), Some(err)) => {
                    format!("result<{}, {}>", Self::spelling(ok), Self::spelling(err))
                }
            },
            Ty::Named(id) => Self::name(*id),
            Ty::Consumed(index) => Self::consumed_name(*index),
        }
    }

    /// Render the copied state import and its initialization export.
    pub(crate) fn wit(&self) -> String {
        let mut text = format!("\ninterface {} {{\n", self.binding_name());
        // One `use` per interface, in the order the state first reaches its types.
        let mut interfaces: Vec<(&str, Vec<String>)> = Vec::new();
        for (index, consumed) in self.consumed.iter().enumerate() {
            let named = format!("{} as {}", consumed.name, Self::consumed_name(index));
            match interfaces
                .iter_mut()
                .find(|(identity, _)| *identity == consumed.identity)
            {
                Some((_, names)) => names.push(named),
                None => interfaces.push((&consumed.identity, vec![named])),
            }
        }
        for (identity, names) in interfaces {
            text.push_str(&format!("  use {identity}.{{{}}};\n", names.join(", ")));
        }
        for (id, node) in self.nodes.iter().enumerate() {
            let name = Self::name(id);
            match &node.kind {
                NodeKind::Record(fields) => text.push_str(&record(&name, fields)),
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
                            text.push_str(&record(&format!("{name}-{}", wit::kebab(case)), fields));
                        }
                    }

                    text.push_str(&format!("  variant {name} {{\n"));
                    for (case, payload) in cases {
                        let case_name = wit::escaped(&wit::kebab(case));
                        let payload = match payload {
                            Case::None => String::new(),
                            Case::Value(ty) => format!("({})", Self::spelling(ty)),
                            Case::Fields(_) => format!("({name}-{})", wit::kebab(case)),
                        };
                        text.push_str(&format!("    {case_name}{payload},\n"));
                    }
                    text.push_str("  }\n");
                }
            }
        }

        text.push_str(concat!(
            "  record cursor { owner: u64, revision: u64 }\n",
            "  record snapshot { cursor: cursor, value: value }\n",
        ));
        for field in &self.fields {
            let name = wit::kebab(&field.ident);
            let ty = Self::spelling(&field.ty);
            match &field.ty {
                Ty::List(inner) => {
                    text.push_str(&format!(
                        concat!(
                            "  record {name}-entry {{ index: u32, value: {} }}\n",
                            "  variant {name}-change {{ keep, replace({ty}), update(list<{name}-entry>) }}\n",
                        ),
                        Self::spelling(inner),
                        name = name,
                        ty = ty,
                    ));
                }
                _ => {
                    text.push_str(&format!("  variant {name}-change {{ keep, set({ty}) }}\n"));
                }
            }
        }

        text.push_str("  record patch {\n");
        for field in &self.fields {
            let name = wit::kebab(&field.ident);
            text.push_str(&format!("    {}: {name}-change,\n", wit::escaped(&name)));
        }
        text.push_str(concat!(
            "  }\n",
            "  variant commit { stored(cursor), retained(snapshot) }\n",
            "  record failure { code: string, reason: string, message: string }\n",
            "  variant refusal { outside, cancelled, unavailable(failure) }\n",
            "  current: func() -> result<cursor, refusal>;\n",
            "  read: func() -> result<snapshot, refusal>;\n",
            "  apply: func(expected: cursor, change: patch) -> result<commit, refusal>;\n",
            "}\n",
        ));
        text.push_str(&format!(
            concat!(
                "interface {} {{\n",
                "  use {}.{{value}};\n",
                "  variant initial-refusal {{ value(string), rule(string) }}\n",
                "  initial: func() -> result<value, initial-refusal>;\n",
                "  validate: func(value: value) -> result<_, string>;\n",
                "}}\n",
            ),
            self.init_name(),
            self.binding_name(),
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

                let mut attributes = vec![format!(
                    "{}/{}",
                    self.binding_identity(package),
                    Self::name(id),
                )];
                if let NodeKind::Enum(cases) = &node.kind {
                    for (case, payload) in cases {
                        if matches!(payload, Case::Fields(_)) {
                            attributes.push(format!(
                                "{}/{}-{}",
                                self.binding_identity(package),
                                Self::name(id),
                                wit::kebab(case),
                            ));
                        }
                    }
                }
                attributes
            })
            .collect()
    }
}

/// Render one named record without changing its field order.
fn record(name: &str, fields: &[Field]) -> String {
    let mut text = format!("  record {name} {{\n");
    for field in fields {
        text.push_str(&format!(
            "    {}: {},\n",
            wit::escaped(&wit::kebab(&field.ident)),
            Schema::spelling(&field.ty),
        ));
    }
    text.push_str("  }\n");
    text
}

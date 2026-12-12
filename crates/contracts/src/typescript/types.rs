use super::{quoted, resources::target};
use crate::{Error, Kind, PreparedContract, Ty, authoring::TypeName};
use std::collections::{BTreeMap, BTreeSet};

/// Render the types reachable from the exported functions in the host's value form.
pub(super) struct Types<'a> {
    contract: &'a PreparedContract,
    identity: &'a str,
    resources: BTreeMap<u32, String>,
    names: BTreeMap<u32, String>,
    declarations: BTreeMap<String, &'a TypeName<'a>>,
    definitions: BTreeMap<u32, String>,
    rendered: BTreeMap<u32, String>,
}

impl<'a> Types<'a> {
    /// Allocate every reachable type name before rendering signatures.
    pub fn new(
        contract: &'a PreparedContract,
        identity: &'a str,
        names: &'a BTreeMap<u32, TypeName<'a>>,
        occupied: &BTreeSet<String>,
        roots: impl Iterator<Item = Ty>,
        resources: BTreeMap<u32, String>,
    ) -> Result<Self, Error> {
        let mut reached = BTreeSet::new();
        for ty in roots {
            reach(contract, names, ty, &mut reached);
        }
        let named = reached.iter().filter_map(|id| names.get(id));
        let mut spellings = BTreeMap::<&str, BTreeSet<u32>>::new();
        for entry in named.clone() {
            spellings
                .entry(&entry.javascript)
                .or_default()
                .insert(target(contract, entry.id));
        }
        let mut declarations = BTreeMap::<String, &TypeName<'_>>::new();
        let mut generated = BTreeMap::new();
        for entry in named {
            let mut name = if spellings[entry.javascript.as_str()].len() > 1 {
                entry.qualified.clone()
            } else {
                entry.javascript.clone()
            };
            while occupied.contains(&name) {
                name.push('_');
            }
            if let Some(other) = declarations.get(&name) {
                if target(contract, other.id) != target(contract, entry.id) {
                    let mut types = [type_location(other), type_location(entry)];
                    types.sort_unstable();
                    return Err(Error(format!(
                        "{identity}: the WIT types {} and {} both name {name}",
                        types[0], types[1]
                    )));
                }
            } else {
                declarations.insert(name.clone(), entry);
            }
            generated.insert(entry.id, name);
        }
        let mut definitions = BTreeMap::new();
        for (name, entry) in &declarations {
            let id = target(contract, entry.id);
            if names
                .get(&id)
                .is_some_and(|source| source.name == entry.name)
            {
                definitions.insert(id, name.clone());
            } else {
                definitions.entry(id).or_insert_with(|| name.clone());
            }
        }
        Ok(Self {
            contract,
            identity,
            resources,
            names: generated,
            declarations,
            definitions,
            rendered: BTreeMap::new(),
        })
    }

    /// Write one declaration per name, including aliases introduced by WIT `use`.
    pub fn declarations(&mut self) -> Result<String, Error> {
        let mut text = String::new();
        for (name, entry) in std::mem::take(&mut self.declarations) {
            let id = target(self.contract, entry.id);
            let kind = self.contract.kind(id).as_str();
            let definition = if self.definitions[&id] == name {
                self.definition(id)?
            } else {
                self.definitions[&id].clone()
            };
            text.push_str(&format!(
                "/** The WIT {kind} `{}`. */\nexport type {name} = {definition};\n\n",
                entry.name
            ));
        }
        Ok(text)
    }

    /// Spell a primitive, a named type or an inline value type.
    pub fn render(&mut self, ty: Ty) -> Result<String, Error> {
        let primitive = match ty {
            Ty::Bool => "boolean",
            Ty::U8 | Ty::U16 | Ty::U32 | Ty::S8 | Ty::S16 | Ty::S32 | Ty::F32 | Ty::F64 => "number",
            Ty::U64 | Ty::S64 => "bigint",
            Ty::Char | Ty::String => "string",
            Ty::ErrorContext => return Err(self.unsupported("error-context")),
            Ty::Ref(id) => {
                if let Some(name) = self
                    .resources
                    .get(&target(self.contract, id))
                    .or_else(|| self.names.get(&id))
                    .or_else(|| self.rendered.get(&id))
                {
                    return Ok(name.clone());
                }
                let text = self.definition(id)?;
                self.rendered.insert(id, text.clone());
                return Ok(text);
            }
        };
        Ok(primitive.into())
    }

    /// Render a definition with the contract's field and flag spellings.
    fn definition(&mut self, id: u32) -> Result<String, Error> {
        let contract = self.contract;
        let spellings = contract.spellings(id);
        Ok(match contract.kind(id) {
            Kind::Alias(ty) => self.render(*ty)?,
            Kind::Own(id) => self
                .resources
                .get(&target(contract, *id))
                .cloned()
                .ok_or_else(|| self.unsupported("a foreign owned resource"))?,
            Kind::Stream(_) if contract.byte_stream(Ty::Ref(id)) => {
                "AsyncIterableIterator<Uint8Array>".into()
            }
            Kind::Borrow(_) => return Err(self.unsupported("an explicit resource borrow")),
            Kind::List(ty) => {
                let item = self.render(*ty)?;
                if self.union(*ty) {
                    format!("({item})[]")
                } else {
                    format!("{item}[]")
                }
            }
            Kind::Option(ty) => format!("{} | null", self.render(*ty)?),
            Kind::Record(fields) => {
                let fields = fields
                    .iter()
                    .zip(spellings)
                    .map(|(field, name)| Ok(format!("{name}: {}", self.render(field.ty)?)))
                    .collect::<Result<Vec<_>, Error>>()?;
                format!("{{ {} }}", fields.join("; "))
            }
            Kind::Tuple(types) => {
                let types = types
                    .iter()
                    .map(|ty| self.render(*ty))
                    .collect::<Result<Vec<_>, _>>()?;
                format!("[{}]", types.join(", "))
            }
            Kind::Variant(cases) => cases
                .iter()
                .map(|case| self.payload(&case.name, case.ty))
                .collect::<Result<Vec<_>, _>>()?
                .join(" | "),
            Kind::Enum(cases) => cases
                .iter()
                .map(|case| quoted(case))
                .collect::<Vec<_>>()
                .join(" | "),
            Kind::Flags(_) => {
                let fields = spellings
                    .iter()
                    .map(|name| format!("{name}?: boolean"))
                    .collect::<Vec<_>>();
                format!("{{ {} }}", fields.join("; "))
            }
            Kind::Result { ok, err } => format!(
                "{} | {}",
                self.payload("ok", *ok)?,
                self.payload("err", *err)?
            ),
            other => return Err(self.unsupported(other.as_str())),
        })
    }

    /// Detect when an inline array item needs parentheses around a union.
    fn union(&self, ty: Ty) -> bool {
        let Ty::Ref(id) = ty else { return false };
        if self.names.contains_key(&id) {
            return false;
        }
        match self.contract.kind(id) {
            Kind::Alias(ty) => self.union(*ty),
            Kind::Option(_) | Kind::Variant(_) | Kind::Result { .. } => true,
            Kind::Enum(cases) => cases.len() > 1,
            _ => false,
        }
    }

    /// Spell a host variant or result case.
    fn payload(&mut self, tag: &str, ty: Option<Ty>) -> Result<String, Error> {
        let tag = quoted(tag);
        match ty {
            Some(ty) => Ok(format!("{{ tag: {tag}; val: {} }}", self.render(ty)?)),
            None => Ok(format!("{{ tag: {tag} }}")),
        }
    }

    /// Report a type outside the generated host value profile.
    fn unsupported(&self, what: &str) -> Error {
        Error(format!(
            "{}: {what} is outside the portable value profile",
            self.identity
        ))
    }
}

/// Follow a named alias's fields without allocating another name for its target.
fn reach(
    contract: &PreparedContract,
    names: &BTreeMap<u32, TypeName<'_>>,
    ty: Ty,
    reached: &mut BTreeSet<u32>,
) {
    if let Ty::Ref(id) = ty
        && reached.insert(id)
    {
        let definition = if names.contains_key(&id) {
            target(contract, id)
        } else {
            id
        };
        contract
            .kind(definition)
            .children(|child| reach(contract, names, child, reached));
    }
}

/// Identify both the name of a type and the interface that spells it.
fn type_location(entry: &TypeName<'_>) -> String {
    match &entry.interface {
        Some(interface) => format!("{} of {interface}", entry.name),
        None => entry.name.into(),
    }
}

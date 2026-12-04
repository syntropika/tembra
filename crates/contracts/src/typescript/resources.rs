use crate::{Error, Kind, PreparedContract, ResourceIdentity, Ty};
use std::collections::{BTreeMap, BTreeSet};

/// The generated wrapper of one nominal WIT resource.
pub(super) struct Resource {
    pub name: String,
    pub nominal: String,
    pub methods: Vec<String>,
}

/// The resource wrappers and aliases in one client module.
#[derive(Default)]
pub(super) struct Resources {
    pub definitions: BTreeMap<u32, Resource>,
    pub aliases: Vec<String>,
}

/// Follow transparent WIT aliases to their definitions.
pub(super) fn target(contract: &PreparedContract, id: u32) -> u32 {
    match contract.resolved(Ty::Ref(id)) {
        Ty::Ref(target) => target,
        _ => id,
    }
}

/// Allocate one name per nominal definition and keep the interface's aliases.
pub(super) fn resources(
    contract: &PreparedContract,
    local: &BTreeMap<String, u32>,
    identity: &str,
    occupied: &mut BTreeSet<String>,
) -> Result<Resources, Error> {
    let mut groups = BTreeMap::<u32, Vec<&str>>::new();
    for (name, id) in local {
        groups.entry(target(contract, *id)).or_default().push(name);
    }
    let mut groups = groups.into_iter().collect::<Vec<_>>();
    groups.sort_unstable_by_key(|(_, spellings)| spellings[0]);
    let mut resources = Resources::default();
    let mut allocate = |name: &str| {
        let mut name = name.split('-').map(super::capitalize).collect::<String>();
        while !occupied.insert(name.clone()) {
            name.push('_');
        }
        name
    };
    for (id, spellings) in groups {
        let Kind::Resource(ResourceIdentity {
            interface: Some(owner),
            name: Some(declared),
        }) = contract.kind(id)
        else {
            return Err(Error(format!(
                "{identity}: resource has no portable nominal identity"
            )));
        };
        let preferred = if owner == identity && spellings.contains(&declared.as_str()) {
            declared
        } else {
            spellings[0]
        };
        let name = allocate(preferred);
        for spelling in spellings
            .into_iter()
            .filter(|spelling| *spelling != preferred)
        {
            let alias = allocate(spelling);
            resources.aliases.push(format!(
                "/** The transparent WIT resource alias `{spelling}`. */\nexport type {alias} = {name};\n\n"
            ));
        }
        resources.definitions.insert(
            id,
            Resource {
                name,
                nominal: format!("{owner}#{declared}"),
                methods: Vec::new(),
            },
        );
    }
    Ok(resources)
}

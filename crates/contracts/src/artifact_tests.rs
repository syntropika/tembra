use super::*;
use std::borrow::Cow;
use std::collections::BTreeMap;
use wasm_encoder::{CustomSection, Encode, Section};

fn contract(source: &str) -> Contract {
    Contract::from_source("artifact.wit", source, None).unwrap()
}

fn component(contract: &Contract) -> Vec<u8> {
    component_carrying(contract, &[])
}

/// A component of the contract's world whose core module carries the given custom sections, as
/// the component linker keeps those of the compiled code.
fn component_carrying(contract: &Contract, sections: &[(&str, &[u8])]) -> Vec<u8> {
    let mut module = wit_component::dummy_module(
        &contract.resolve,
        contract.world,
        wit_parser::ManglingAndAbi::Standard32,
    );
    wit_component::embed_component_metadata(
        &mut module,
        &contract.resolve,
        contract.world,
        wit_component::StringEncoding::UTF8,
        false,
    )
    .unwrap();
    for (name, data) in sections {
        append(&mut module, name, data);
    }
    wit_component::ComponentEncoder::default()
        .module(&module)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap()
}

/// The digest a registered prepared browser adapter names for `bytes`.
fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

/// Decode the browser metadata of `bytes` as a host that registered their adapter.
fn prepared(bytes: &[u8]) -> Result<PreparedComponent, Error> {
    PreparedComponent::decode(bytes, &[sha256(bytes)])
}

fn append(bytes: &mut Vec<u8>, name: &str, data: &[u8]) {
    let section = CustomSection {
        name: Cow::Borrowed(name),
        data: Cow::Borrowed(data),
    };
    bytes.push(section.id());
    section.encode(bytes);
}

#[test]
fn compiled_contribution_metadata_is_typed_bounded_and_verified_on_decode() {
    let contract = Contract::from_source("hooks.wit", "package test:hooks@1.0.0; interface guard { apply: func(value: u32) -> u32; } world extension { import guard; export guard; }", Some("extension")).unwrap();
    let component = component(&contract);
    let contributions = ComponentRoles {
        contributions: [("test:hooks/guard@1.0.0".into(), -7)].into(),
        ..Default::default()
    };
    let bytes = contract
        .component_artifact(&component, "extension", 1, &contributions)
        .unwrap();
    let decoded = Artifact::decode(&bytes).unwrap();
    assert_eq!(decoded.contributions, contributions.contributions);
    assert!(decoded.hooks.is_empty());
    let invalid = ComponentRoles {
        contributions: [("test:hooks/missing@1.0.0".into(), 1)].into(),
        ..Default::default()
    };
    assert!(
        contract
            .component_artifact(&component, "extension", 1, &invalid)
            .is_err()
    );
    let identity = Identity {
        name: "extension".into(),
        api_version: 1,
        world: "extension".into(),
    };
    let mut forged = component;
    crate::artifact::append_section(
        &mut forged,
        "tembra:orb",
        &crate::artifact::encode_orb_roles(&identity, contract.prepared(), &invalid),
    );
    assert!(Artifact::decode(&forged).is_err());
    let mut source = crate::artifact::COMPONENT_HEADER.to_vec();
    crate::artifact::append_section(
        &mut source,
        "tembra:orb",
        &crate::artifact::encode_orb_roles(&identity, contract.prepared(), &contributions),
    );
    crate::artifact::append_section(&mut source, "tembra:source", b"globalThis.__tembraOrb={}");
    assert!(Artifact::decode(&source).is_err());
}

/// A compiled provider exports the hook it declares and imports it to run its plan. The artifact
/// carries the composition; a shape the composition refuses, a role the world does not export,
/// an interface in both roles and a source bundle claiming the role are all refused.
#[test]
fn compiled_hook_declarations_travel_in_the_artifact_and_are_checked() {
    let contract = Contract::from_source("hooks.wit", "package test:hooks@1.0.0; interface guard { record admission { value: s32, blocked: bool } apply: func(input: admission) -> admission; } interface gate { admit: func(value: s32) -> admission; use guard.{admission}; } world provider { import guard; export guard; export gate; }", Some("provider")).unwrap();
    let component = component(&contract);
    let identity = "test:hooks/guard@1.0.0";
    let roles = ComponentRoles {
        hooks: [(identity.into(), HookComposition::Waterfall)].into(),
        ..Default::default()
    };
    let bytes = contract
        .component_artifact(&component, "gate", 1, &roles)
        .unwrap();
    let decoded = Artifact::decode(&bytes).unwrap();
    assert_eq!(decoded.hooks, roles.hooks);
    assert!(decoded.contributions.is_empty());
    // A browser decodes the same declaration from the metadata its prepared adapter names.
    let browser = prepared(&bytes).unwrap();
    assert_eq!(browser.hooks, roles.hooks);
    assert_eq!(
        browser.describe_hooks(),
        serde_json::json!({ identity: "waterfall" })
    );
    for refused in [
        ComponentRoles {
            hooks: [(identity.into(), HookComposition::Series)].into(),
            ..Default::default()
        },
        ComponentRoles {
            hooks: [("test:hooks/gate@1.0.0".into(), HookComposition::Waterfall)].into(),
            ..Default::default()
        },
        ComponentRoles {
            hooks: [(identity.into(), HookComposition::Waterfall)].into(),
            contributions: [(identity.into(), 0)].into(),
            ..Default::default()
        },
    ] {
        assert!(
            contract
                .component_artifact(&component, "gate", 1, &refused)
                .is_err()
        );
        // Forged metadata is refused by the browser decoder exactly as by the native one.
        let mut forged = component.clone();
        crate::artifact::append_section(
            &mut forged,
            "tembra:orb",
            &crate::artifact::encode_orb_roles(
                &Identity {
                    name: "gate".into(),
                    api_version: 1,
                    world: "provider".into(),
                },
                contract.prepared(),
                &refused,
            ),
        );
        assert!(Artifact::decode(&forged).is_err());
        assert!(prepared(&forged).is_err());
    }
    let packaged = Identity {
        name: "gate".into(),
        api_version: 1,
        world: "provider".into(),
    };
    let mut source = crate::artifact::COMPONENT_HEADER.to_vec();
    crate::artifact::append_section(
        &mut source,
        "tembra:orb",
        &crate::artifact::encode_orb_roles(&packaged, contract.prepared(), &roles),
    );
    crate::artifact::append_section(&mut source, "tembra:source", b"globalThis.__tembraOrb={}");
    assert!(Artifact::decode(&source).is_err());
}

/// A compiled service's lifetime and linger travel in the component roles and are applied by
/// the implementation check. A policy for an interface that is no service (a hook callback, a kernel
/// callback, an import, an unknown identity), a lingering host-lifetime object and a source
/// bundle claiming a policy are refused.
#[test]
fn compiled_service_policies_travel_in_the_artifact_and_are_checked() {
    let contract = Contract::from_source("policies.wit", "package test:policies@1.0.0; interface guard { apply: func(value: u32) -> u32; } interface ledger { count: func() -> u32; } world book { import guard; export guard; export ledger; import tembra:guest/state@1.0.0; export tembra:guest/state-init@1.0.0; }", Some("book")).unwrap();
    let component = component(&contract);
    let ledger = "test:policies/ledger@1.0.0";
    let roles = ComponentRoles {
        hooks: [(
            "test:policies/guard@1.0.0".into(),
            HookComposition::Waterfall,
        )]
        .into(),
        services: [(
            ledger.into(),
            ServicePolicy {
                lifetime: Lifetime::Host,
                linger_ms: 0,
            },
        )]
        .into(),
        ..Default::default()
    };
    let bytes = contract
        .component_artifact(&component, "book", 1, &roles)
        .unwrap();
    let decoded = Artifact::decode(&bytes).unwrap();
    assert!(decoded.contributions.is_empty());
    assert_eq!(decoded.hooks, roles.hooks);
    assert_eq!(decoded.services, roles.services);
    // A browser decodes the same policies from the metadata its prepared adapter names.
    let browser = prepared(&bytes).unwrap();
    assert_eq!(browser.hooks, roles.hooks);
    assert_eq!(browser.services, roles.services);
    assert_eq!(
        browser.describe_services(),
        serde_json::json!({ ledger: { "lifetime": "host", "linger_ms": 0 } })
    );
    let lingering = ComponentRoles {
        services: [(
            ledger.into(),
            ServicePolicy {
                lifetime: Lifetime::Referenced,
                linger_ms: 2_500,
            },
        )]
        .into(),
        ..Default::default()
    };
    let decoded = Artifact::decode(
        &contract
            .component_artifact(&component, "book", 1, &lingering)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(decoded.services[ledger].linger_ms, 2_500);
    let policy = |identity: &str, lifetime, linger_ms| ComponentRoles {
        hooks: roles.hooks.clone(),
        services: [(
            identity.into(),
            ServicePolicy {
                lifetime,
                linger_ms,
            },
        )]
        .into(),
        ..Default::default()
    };
    for (refused, reason) in [
        (
            policy("test:policies/guard@1.0.0", Lifetime::Host, 0),
            "a hook callback",
        ),
        (
            policy("tembra:guest/state-init@1.0.0", Lifetime::Host, 0),
            "a kernel callback",
        ),
        (
            policy("tembra:guest/state@1.0.0", Lifetime::Host, 0),
            "an import",
        ),
        (
            policy("test:policies/missing@1.0.0", Lifetime::Host, 0),
            "an unknown interface",
        ),
        (
            policy(ledger, Lifetime::Host, 10),
            "a lingering host object",
        ),
    ] {
        assert!(
            contract
                .component_artifact(&component, "book", 1, &refused)
                .is_err(),
            "{reason}"
        );
        let identity = Identity {
            name: "book".into(),
            api_version: 1,
            world: "book".into(),
        };
        let mut forged = component.clone();
        crate::artifact::append_section(
            &mut forged,
            "tembra:orb",
            &crate::artifact::encode_orb_roles(&identity, contract.prepared(), &refused),
        );
        assert!(Artifact::decode(&forged).is_err(), "{reason}");
        assert!(prepared(&forged).is_err(), "{reason}");
    }
    let mut source = crate::artifact::COMPONENT_HEADER.to_vec();
    crate::artifact::append_section(
        &mut source,
        "tembra:orb",
        &crate::artifact::encode_orb_roles(
            &Identity {
                name: "book".into(),
                api_version: 1,
                world: "book".into(),
            },
            contract.prepared(),
            &lingering,
        ),
    );
    crate::artifact::append_section(&mut source, "tembra:source", b"globalThis.__tembraOrb={}");
    assert!(Artifact::decode(&source).is_err());
}

/// A world declaring a hook, contributing to another and offering a service, as `#[orb]` derives
/// one; its manifest names the three roles.
const EMBEDDED: &str = "package test:embedded@1.0.0; interface guard { apply: func(value: u32) -> u32; } interface audit { observe: func(value: u32); } interface ledger { count: func() -> u32; } world book { import guard; export guard; import audit; export audit; export ledger; }";

/// The manifest `#[orb]` writes into its component's core module.
fn manifest(json: &str) -> Vec<u8> {
    let contract = Contract::from_source("embedded.wit", EMBEDDED, Some("book")).unwrap();
    component_carrying(&contract, &[("tembra:manifest", json.as_bytes())])
}

/// The roles a component built with `#[orb]` carries are read from the custom section of its core
/// module, checked against the contract and packaged as they are; a component without the section
/// carries none.
#[test]
fn roles_embedded_in_the_core_module_are_read_and_packaged() {
    let contract = Contract::from_source("embedded.wit", EMBEDDED, Some("book")).unwrap();
    let component = manifest(
        r#"{"contributes":{"test:embedded/audit@1.0.0":-3},"declares":{"test:embedded/guard@1.0.0":"waterfall"},"services":{"test:embedded/ledger@1.0.0":{"lifetime":"host","linger_ms":0}},"wit":"../wit"}"#,
    );
    let host = ServicePolicy {
        lifetime: Lifetime::Host,
        linger_ms: 0,
    };
    assert_eq!(
        EmbeddedManifest::read(&component).unwrap(),
        EmbeddedManifest {
            contributes: [("test:embedded/audit@1.0.0".into(), -3)].into(),
            declares: [(
                "test:embedded/guard@1.0.0".into(),
                HookComposition::Waterfall
            )]
            .into(),
            services: [("test:embedded/ledger@1.0.0".into(), host)].into(),
            references: BTreeMap::new(),
            states: BTreeMap::new(),
            wit: Some("../wit".into()),
        }
    );
    let roles = contract.embedded_roles(&component).unwrap();
    assert_eq!(
        roles,
        ComponentRoles {
            contributions: [("test:embedded/audit@1.0.0".into(), -3)].into(),
            references: BTreeMap::new(),
            states: BTreeMap::new(),
            hooks: [(
                "test:embedded/guard@1.0.0".into(),
                HookComposition::Waterfall
            )]
            .into(),
            services: [("test:embedded/ledger@1.0.0".into(), host)].into(),
        }
    );
    let decoded = Artifact::decode(
        &contract
            .component_artifact(&component, "book", 1, &roles)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(decoded.contributions, roles.contributions);
    assert_eq!(decoded.hooks, roles.hooks);
    assert_eq!(decoded.services, roles.services);
    // A component built without the macro carries no manifest and no roles.
    let plain = component_carrying(&contract, &[]);
    assert_eq!(
        EmbeddedManifest::read(&plain).unwrap(),
        EmbeddedManifest::default()
    );
    assert_eq!(
        contract.embedded_roles(&plain).unwrap(),
        ComponentRoles::default()
    );
}

/// A manifest naming a role the contract does not offer, or that is no manifest at all, is
/// refused before any packaging.
#[test]
fn embedded_roles_the_contract_does_not_offer_are_refused() {
    let contract = Contract::from_source("embedded.wit", EMBEDDED, Some("book")).unwrap();
    for (json, refusal) in [
        (
            r#"{"declares":{"test:embedded/ledger@1.0.0":"series"}}"#,
            "#[hook] declares test:embedded/ledger@1.0.0, but the contract does not import and export it",
        ),
        (
            r#"{"declares":{"test:embedded/guard@1.0.0":"waterfall"},"contributes":{"test:embedded/guard@1.0.0":1}}"#,
            "#[hook] contributes to test:embedded/guard@1.0.0, but the contract does not import and export it as a contribution",
        ),
        (
            r#"{"contributes":{"test:embedded/missing@1.0.0":1}}"#,
            "#[hook] contributes to test:embedded/missing@1.0.0, but the contract does not import and export it as a contribution",
        ),
        (
            r#"{"services":{"test:embedded/guard@1.0.0":{"lifetime":"host"}}}"#,
            "#[service] names a lifetime for test:embedded/guard@1.0.0, but the contract does not export it as a service",
        ),
        (
            r#"{"services":{"test:embedded/missing@1.0.0":{"linger_ms":10}}}"#,
            "#[service] names a lifetime for test:embedded/missing@1.0.0, but the contract does not export it as a service",
        ),
    ] {
        assert_eq!(
            contract.embedded_roles(&manifest(json)).unwrap_err().0,
            refusal
        );
    }
    for malformed in [r#"{"priorities":{}}"#, r#""waterfall""#, "{"] {
        let error = contract.embedded_roles(&manifest(malformed)).unwrap_err();
        assert!(
            error
                .0
                .starts_with("the tembra:manifest section is not a JSON object"),
            "{error}"
        );
    }
}

/// The provider interface a keyed import reaches, with a record and an asynchronous function.
const COUNTER: &str = "interface counter {
    record tally { key: list<string>, count: u32 }
    add: func(amount: u32) -> u32;
    read: async func() -> tally;
  }";

/// A world importing a keyed view as `#[orb]` derives it for
/// `import("example:counters/counter@1.0.0", keyed)`: a resource of the provider interface's name
/// whose methods are its functions, the provider's record `use`d from it, and `get`.
fn keyed() -> String {
    format!(
        "package example:router@1.0.0;
interface routing {{ route: async func(key: string) -> result<u32, string>; }}
interface counter-ref {{
  use example:counters/counter@1.0.0.{{tally}};
  resource counter {{ add: func(amount: u32) -> u32; read: async func() -> tally; }}
  get: async func(key: list<string>) -> result<counter, string>;
}}
world router {{ import counter-ref; export routing; }}
package example:counters@1.0.0 {{ {COUNTER} }}
"
    )
}

/// The reference views a component built with `#[orb]` carries are read from its manifest and
/// packaged as they are: the artifact's view reaches the provider interface with the signature
/// the provider's own contract gives it. A manifest written before keyed imports has no
/// `references` and carries none.
#[test]
fn reference_views_embedded_in_the_core_module_are_read_and_packaged() {
    let contract = Contract::from_source("router.wit", &keyed(), Some("router")).unwrap();
    let references: BTreeMap<String, String> = [(
        "example:router/counter-ref@1.0.0".to_owned(),
        "example:counters/counter@1.0.0".to_owned(),
    )]
    .into();
    let component = component_carrying(
        &contract,
        &[(
            "tembra:manifest",
            br#"{"contributes":{},"declares":{},"services":{},"references":{"example:router/counter-ref@1.0.0":"example:counters/counter@1.0.0"},"wit":"../counters"}"#,
        )],
    );
    assert_eq!(
        EmbeddedManifest::read(&component).unwrap().references,
        references
    );
    let roles = contract.embedded_roles(&component).unwrap();
    assert_eq!(
        roles,
        ComponentRoles {
            references: references.clone(),
            ..Default::default()
        }
    );
    let decoded = Artifact::decode(
        &contract
            .component_artifact(&component, "router", 1, &roles)
            .unwrap(),
    )
    .unwrap();
    let view = &decoded.contract.references()["example:router/counter-ref@1.0.0"];
    assert_eq!(view.interface, "example:counters/counter@1.0.0");
    let provider = Contract::from_source(
        "counters.wit",
        &format!("package example:counters@1.0.0; {COUNTER} world provider {{ export counter; }}"),
        Some("provider"),
    )
    .unwrap()
    .plan("counters", 1, &BTreeMap::new())
    .unwrap();
    assert_eq!(
        Some(&view.signature),
        provider.orb.services[0].signature.as_ref()
    );
    let older = component_carrying(
        &contract,
        &[(
            "tembra:manifest",
            br#"{"contributes":{},"declares":{},"services":{},"wit":"../counters"}"#,
        )],
    );
    assert!(
        EmbeddedManifest::read(&older)
            .unwrap()
            .references
            .is_empty()
    );
    assert!(
        contract
            .embedded_roles(&older)
            .unwrap()
            .references
            .is_empty()
    );
}

/// A view the manifest names must be an interface the world imports and does not export.
#[test]
fn reference_views_the_contract_does_not_import_are_refused() {
    let contract = Contract::from_source("embedded.wit", EMBEDDED, Some("book")).unwrap();
    for view in [
        "test:embedded/missing@1.0.0",
        "test:embedded/ledger@1.0.0",
        "test:embedded/guard@1.0.0",
    ] {
        let json = format!(r#"{{"references":{{"{view}":"test:other/counter@1.0.0"}}}}"#);
        assert_eq!(
            contract.embedded_roles(&manifest(&json)).unwrap_err().0,
            format!(
                "#[orb] imports test:other/counter@1.0.0 by key through the view {view}, but the contract does not import the view"
            )
        );
    }
}

/// A world importing by key the interface it implements, as `#[orb]` derives one for a proxy: the
/// view's `use` of the interface's types makes elaboration import the interface the world exports,
/// for its types only, while the world itself imports the view alone.
fn proxy() -> String {
    format!(
        "package example:router@1.0.0;
interface counter-ref {{
  use example:counters/counter@1.0.0.{{tally}};
  resource counter {{ add: func(amount: u32) -> u32; read: async func() -> tally; }}
  get: async func(key: list<string>) -> result<counter, string>;
}}
world proxy {{ import counter-ref; export example:counters/counter@1.0.0; }}
package example:counters@1.0.0 {{ {COUNTER} }}
"
    )
}

/// An interface the world exports and imports only because a view `use`s its types is no hook: a
/// world pairs an import with an export only when it imports the interface itself. The manifest's
/// lifetime for the implemented interface is a service's, the view is read as a reference, both are
/// packaged, and a hook role naming the interface is refused as for one the world never imports.
/// The kernel binds the view alone: the type-only import needs no provider.
#[test]
fn an_interface_imported_only_for_its_types_stays_a_service() {
    const COUNTER_ID: &str = "example:counters/counter@1.0.0";
    const VIEW: &str = "example:router/counter-ref@1.0.0";
    let contract = Contract::from_source("proxy.wit", &proxy(), Some("proxy")).unwrap();
    let manifest =
        |json: &str| component_carrying(&contract, &[("tembra:manifest", json.as_bytes())]);
    let component = manifest(&format!(
        r#"{{"services":{{"{COUNTER_ID}":{{"lifetime":"host"}}}},"references":{{"{VIEW}":"{COUNTER_ID}"}}}}"#
    ));
    let roles = contract.embedded_roles(&component).unwrap();
    let host = ServicePolicy {
        lifetime: Lifetime::Host,
        linger_ms: 0,
    };
    assert_eq!(
        roles,
        ComponentRoles {
            services: [(COUNTER_ID.into(), host)].into(),
            references: [(VIEW.to_owned(), COUNTER_ID.to_owned())].into(),
            ..Default::default()
        }
    );
    let decoded = Artifact::decode(
        &contract
            .component_artifact(&component, "proxy", 1, &roles)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(decoded.services, roles.services);
    assert!(decoded.contributions.is_empty() && decoded.hooks.is_empty());
    assert_eq!(decoded.contract.references()[VIEW].interface, COUNTER_ID);
    for (json, refusal) in [
        (
            format!(r#"{{"declares":{{"{COUNTER_ID}":"series"}}}}"#),
            format!(
                "#[hook] declares {COUNTER_ID}, but the contract does not import and export it"
            ),
        ),
        (
            format!(r#"{{"contributes":{{"{COUNTER_ID}":1}}}}"#),
            format!(
                "#[hook] contributes to {COUNTER_ID}, but the contract does not import and export it as a contribution"
            ),
        ),
    ] {
        assert_eq!(
            contract.embedded_roles(&manifest(&json)).unwrap_err().0,
            refusal
        );
    }
    let provider = crate::OrbProvider {
        orb: "counters".into(),
        api_version: 1,
    };
    let bindings = contract
        .providers(
            &[(VIEW.to_owned(), provider)].into(),
            &crate::Grants::default(),
        )
        .unwrap();
    assert_eq!(
        bindings,
        BTreeMap::from([(
            VIEW.to_owned(),
            crate::Binding::Orb {
                name: "counters".into(),
                api_version: 1,
            },
        )])
    );
    let plan = contract.plan("proxy", 1, &bindings).unwrap();
    assert_eq!(
        plan.orb
            .services
            .iter()
            .map(|service| service.name.as_str())
            .collect::<Vec<_>>(),
        [format!("proxy::{COUNTER_ID}").as_str()]
    );
    assert_eq!(
        plan.orb
            .requires
            .iter()
            .map(|requirement| requirement.orb.as_str())
            .collect::<Vec<_>>(),
        ["counters"]
    );
}

/// A world importing by key the hook-shaped interface it implements: the view `use`s the record of
/// its one callback, so elaboration imports the interface the world exports, for its types only.
const GUARD_PROXY: &str = "package example:router@1.0.0;
interface guard-ref {
  use example:admission/guard@1.0.0.{admission};
  resource guard { apply: func(input: admission) -> admission; }
  get: async func(key: list<string>) -> result<guard, string>;
}
world proxy { import guard-ref; export example:admission/guard@1.0.0; }
package example:admission@1.0.0 {
  interface guard { record admission { value: s32, blocked: bool } apply: func(input: admission) -> admission; }
}
";

/// A contribution passed beside the manifest, as the Node binding's `contributes` passes one,
/// pairs the hook's export with the world's own import of it, which installation binds to the Orb
/// declaring the hook. An interface the world imports only because a view `use`s its types pairs
/// with nothing, and installation would find no provider to select for it: packaging refuses the
/// contribution, as `embedded_roles` refuses it in a manifest, and so does decoding an artifact
/// claiming it.
#[test]
fn a_contribution_to_an_interface_imported_only_for_its_types_is_refused() {
    const GUARD: &str = "example:admission/guard@1.0.0";
    const VIEW: &str = "example:router/guard-ref@1.0.0";
    let contract = Contract::from_source("proxy.wit", GUARD_PROXY, Some("proxy")).unwrap();
    let manifest = format!(r#"{{"references":{{"{VIEW}":"{GUARD}"}}}}"#);
    let component = component_carrying(&contract, &[("tembra:manifest", manifest.as_bytes())]);
    let mut roles = contract.embedded_roles(&component).unwrap();
    contract
        .component_artifact(&component, "proxy", 1, &roles)
        .unwrap();
    roles.contributions.insert(GUARD.into(), 0);
    let refusal = format!("{GUARD}: a contribution must import its WIT callback interface");
    assert_eq!(
        contract
            .component_artifact(&component, "proxy", 1, &roles)
            .unwrap_err()
            .0,
        refusal
    );
    let identity = Identity {
        name: "proxy".into(),
        api_version: 1,
        world: "proxy".into(),
    };
    let mut forged = component;
    crate::artifact::append_section(
        &mut forged,
        "tembra:orb",
        &crate::artifact::encode_orb_roles(&identity, contract.prepared(), &roles),
    );
    assert_eq!(Artifact::decode(&forged).err().unwrap().0, refusal);
}

/// A world importing an interface that `use`s a resource of the interface it implements, as
/// `#[orb]` derives one for `import = "example:docs/index@1.0.0"` beside
/// `#[service("example:docs/store@1.0.0")]`: elaboration imports the implemented interface for
/// the resource's type, and an import holding a resource is callable.
const DOCS_PROXY: &str = "package example:docs@1.0.0;
interface store {
  resource doc { constructor(title: string); title: func() -> string; }
}
interface index {
  use store.{doc};
  search: func(q: string) -> list<doc>;
}
world proxy { import index; export store; }
";

/// An import pairs with an export, as a hook, only when the world imports the interface itself,
/// at installation as at packaging: an interface the world exports and imports only because
/// another import `use`s its resource is a service, which packaging accepts with its lifetime,
/// and its import binds like any other callable import, to the provider the installer names, the
/// one serving the import that `use`s the resource. Without one it is missing a provider; it is no
/// entry to a hook, which the Orb never declared, so installation refused the packaged Orb.
#[test]
fn an_interface_imported_for_its_resource_binds_to_a_provider_not_to_a_hook() {
    const STORE: &str = "example:docs/store@1.0.0";
    const INDEX: &str = "example:docs/index@1.0.0";
    let contract = Contract::from_source("proxy.wit", DOCS_PROXY, Some("proxy")).unwrap();
    let manifest = format!(r#"{{"services":{{"{STORE}":{{"lifetime":"host"}}}}}}"#);
    let component = component_carrying(&contract, &[("tembra:manifest", manifest.as_bytes())]);
    let roles = contract.embedded_roles(&component).unwrap();
    assert_eq!(
        roles,
        ComponentRoles {
            services: [(
                STORE.into(),
                ServicePolicy {
                    lifetime: Lifetime::Host,
                    linger_ms: 0,
                },
            )]
            .into(),
            ..Default::default()
        }
    );
    contract
        .component_artifact(&component, "proxy", 1, &roles)
        .unwrap();
    let indexer = || crate::OrbProvider {
        orb: "indexer".into(),
        api_version: 1,
    };
    let error = contract
        .providers(
            &[(INDEX.to_owned(), indexer())].into(),
            &crate::Grants::default(),
        )
        .unwrap_err();
    assert_eq!(
        (error.reason.as_str(), error.message.as_str()),
        (
            "wit_binding",
            format!("{STORE}: missing Orb provider requirement").as_str()
        )
    );
    let requires = [(INDEX.to_owned(), indexer()), (STORE.to_owned(), indexer())].into();
    let bindings = contract
        .providers(&requires, &crate::Grants::default())
        .unwrap();
    let bound = crate::Binding::Orb {
        name: "indexer".into(),
        api_version: 1,
    };
    assert_eq!(
        bindings,
        BTreeMap::from([(INDEX.to_owned(), bound.clone()), (STORE.to_owned(), bound)])
    );
    contract
        .check_hooks(&Implementation::default(), &bindings)
        .unwrap();
    let plan = contract.plan("proxy", 1, &bindings).unwrap();
    assert_eq!(
        plan.orb
            .services
            .iter()
            .map(|service| service.name.as_str())
            .collect::<Vec<_>>(),
        [format!("proxy::{STORE}").as_str()]
    );
    assert_eq!(
        plan.orb
            .requires
            .iter()
            .map(|requirement| requirement.orb.as_str())
            .collect::<Vec<_>>(),
        ["indexer"]
    );
}

/// The manifest is the section of the first core module holding one, in the order of the binary,
/// the modules of nested components included; a core module is no component.
#[test]
fn the_manifest_is_read_from_the_first_core_module_holding_one() {
    let module = |manifest: Option<&str>| {
        let mut module = wasm_encoder::Module::new();
        if let Some(manifest) = manifest {
            module.section(&CustomSection {
                name: Cow::Borrowed("tembra:manifest"),
                data: Cow::Borrowed(manifest.as_bytes()),
            });
        }
        module
    };
    let mut nested = wasm_encoder::Component::new();
    nested.section(&wasm_encoder::ModuleSection(&module(Some(
        r#"{"wit":"nested"}"#,
    ))));
    let mut component = wasm_encoder::Component::new();
    component.section(&wasm_encoder::ModuleSection(&module(None)));
    component.section(&wasm_encoder::NestedComponentSection(&nested));
    component.section(&wasm_encoder::ModuleSection(&module(Some(
        r#"{"wit":"later"}"#,
    ))));
    assert_eq!(
        EmbeddedManifest::read(&component.finish()).unwrap().wit,
        Some("nested".into())
    );
    assert!(EmbeddedManifest::read(&module(Some("{}")).finish()).is_err());
}

/// `#[orb]` writes the manifest it serializes, which reads back as it was. One without a keyed
/// import or a consumed directory leaves `references` and `wit` out, as before keyed imports.
#[test]
fn a_serialized_manifest_reads_back_as_written() {
    let written = EmbeddedManifest {
        contributes: [("test:embedded/audit@1.0.0".into(), -3)].into(),
        declares: [(
            "test:embedded/guard@1.0.0".into(),
            HookComposition::Waterfall,
        )]
        .into(),
        services: [(
            "test:embedded/ledger@1.0.0".into(),
            ServicePolicy {
                lifetime: Lifetime::Host,
                linger_ms: 0,
            },
        )]
        .into(),
        references: [(
            "example:router/counter-ref@1.0.0".into(),
            "example:counters/counter@1.0.0".into(),
        )]
        .into(),
        states: BTreeMap::new(),
        wit: Some("../wit".into()),
    };
    let json = serde_json::to_string(&written).unwrap();
    assert_eq!(
        EmbeddedManifest::read(&manifest(&json)).unwrap(),
        written,
        "{json}"
    );
    let plain = EmbeddedManifest {
        references: BTreeMap::new(),
        wit: None,
        ..written
    };
    assert_eq!(
        serde_json::to_string(&plain).unwrap(),
        r#"{"contributes":{"test:embedded/audit@1.0.0":-3},"declares":{"test:embedded/guard@1.0.0":"waterfall"},"services":{"test:embedded/ledger@1.0.0":{"lifetime":"host","linger_ms":0}}}"#
    );
}

#[test]
fn source_and_compiled_artifacts_round_trip_without_executing_source() {
    let contract = contract(
        "package test:artifact; interface values { read: func() -> u32; } world run { export values; }",
    );
    let source = contract
        .source_artifact("throw new Error('must not execute')", "example", 1)
        .unwrap();
    let decoded = Artifact::decode(&source).unwrap();
    assert_eq!(
        match &decoded.implementation {
            ArtifactImplementation::Source(source) => Some(source.as_str()),
            _ => None,
        },
        Some("throw new Error('must not execute')")
    );
    assert_eq!(decoded.identity.name, "example");
    let compiled = component(&contract);
    let packed = contract
        .component_artifact(&compiled, "example", 1, &Default::default())
        .unwrap();
    let decoded = Artifact::decode(&packed).unwrap();
    assert_eq!(
        match decoded.implementation {
            ArtifactImplementation::Component(bytes) => bytes,
            _ => panic!("expected component"),
        },
        packed
    );

    assert!(
        contract
            .component_artifact(&packed, "example", 1, &Default::default())
            .is_err()
    );
}

#[test]
fn malformed_duplicate_unknown_and_forged_artifact_metadata_is_rejected() {
    let contract = contract("package test:artifact; world run {}");
    let original = contract
        .source_artifact("globalThis.__tembraOrb={}", "example", 1)
        .unwrap();
    for (name, data) in [
        ("tembra:source", b"other".as_slice()),
        ("tembra:unknown", b"value"),
        ("tembra:orb", br#"{"name":" ","apiVersion":0}"#),
    ] {
        let mut bytes = original.clone();
        append(&mut bytes, name, data);
        assert!(Artifact::decode(&bytes).is_err(), "accepted {name}");
    }
    assert!(Artifact::decode(&contract.encode().unwrap()).is_err());
    let mut compiled = contract
        .component_artifact(&component(&contract), "example", 1, &Default::default())
        .unwrap();
    append(&mut compiled, "tembra:source", b"pretend source");
    assert!(Artifact::decode(&compiled).is_err());
}

#[test]
fn nested_component_metadata_cannot_override_the_containing_orb() {
    let contract = contract("package test:artifact; world run {}");
    let mut nested = wasm_encoder::Module::new();
    nested.section(&CustomSection {
        name: Cow::Borrowed("tembra:source"),
        data: Cow::Borrowed(b"ignored"),
    });
    let mut compiled = wasm_encoder::Component::new();
    compiled.section(&wasm_encoder::ModuleSection(&nested));
    let packed = contract
        .component_artifact(&compiled.finish(), "example", 1, &Default::default())
        .unwrap();
    assert!(matches!(
        Artifact::decode(&packed).unwrap().implementation,
        ArtifactImplementation::Component(_)
    ));
}

#[test]
fn compiled_imports_must_match_the_declared_world_before_linking() {
    let expected = contract(
        "package test:artifact; interface values { read: func() -> u32; } world run { export values; }",
    );
    let hidden = contract(
        "package test:artifact; interface values { read: func() -> u32; } interface secret { read: func() -> u32; } world run { import secret; export values; }",
    );
    assert!(
        expected
            .check_component_exports(&component(&hidden))
            .unwrap_err()
            .0
            .contains("import signatures")
    );
}

#[test]
fn canonical_javascript_names_resolve_imports_without_reverse_guessing() {
    let contract = contract(
        "package test:names; interface values { get-HTTP: func() -> u32; } world run { import values; }",
    );
    assert_eq!(javascript_name("get-HTTP"), "getHttp");
    assert_eq!(
        contract.describe()["javascriptNames"]["get-HTTP"],
        "getHttp"
    );
    // Guests map spellings through `javascriptNames`; slots bind only the original WIT name.
    assert!(
        contract
            .bind("test:names/values", "get-HTTP", false)
            .is_ok()
    );
    for spelling in ["getHttp", "getHTTP"] {
        assert!(contract.bind("test:names/values", spelling, false).is_err());
    }
}

#[test]
fn checked_implementations_share_aliases_lifetimes_and_original_method_names() {
    let contract = contract(
        "package test:names; interface values { get-HTTP: func() -> u32; } world run { export values; }",
    );
    let services = contract
        .check_implementation(
            "example",
            1,
            Implementation {
                name: Some("example".into()),
                api_version: Some(1),
                hooks: Default::default(),
                contributes: Default::default(),
                services: BTreeMap::from([(
                    "values".into(),
                    ServiceImplementation {
                        methods: std::collections::BTreeSet::from(["getHttp".into()]),
                        lifetime: Some(Lifetime::Host),
                        linger: Some(17),
                        access: false,
                    },
                )]),
            },
        )
        .unwrap();
    assert_eq!(services.len(), 1);
    let service = &services[0];
    assert_eq!(service.name, "example::test:names/values");
    assert_eq!(service.interface, "test:names/values");
    assert_eq!(service.alias, "values");
    assert_eq!(service.methods["get-HTTP"], "getHttp");
    assert_eq!(
        tembra_core::Lifetime::from(service.lifetime),
        tembra_core::Lifetime::Host
    );
    assert_eq!(service.linger, 17);
    assert!(service.signature.is_some());
}

#[test]
fn colliding_javascript_service_and_method_names_fail_before_installation() {
    let mut resolve = wit_parser::Resolve::default();
    resolve
        .push_str(
            "one.wit",
            "package test:one; interface store { read: func(); }",
        )
        .unwrap();
    resolve
        .push_str(
            "two.wit",
            "package test:two; interface store { read: func(); }",
        )
        .unwrap();
    let package = resolve
        .push_str(
            "world.wit",
            "package test:composition; world run { export test:one/store; export test:two/store; }",
        )
        .unwrap();
    let world = resolve.select_world(&[package], None).unwrap();
    let contract = Contract::new(resolve, world, None).unwrap();
    let error = contract.plan("stores", 1, &BTreeMap::new()).unwrap_err();
    assert!(error.0.contains("ambiguous JavaScript service store"));
    assert!(Contract::from_source("methods.wit", "package test:names; interface values { get-HTTP: func(); get-http: func(); } world run { export values; }", None).is_err());
}

#[test]
fn forged_compiled_contracts_are_checked_against_the_real_component() {
    let real = contract(
        "package test:artifact; interface values { read: func() -> u32; } world run { export values; }",
    );
    let claimed = contract(
        "package test:artifact; interface values { read: func() -> string; } world run { export values; }",
    );
    let identity = Identity {
        name: "example".into(),
        api_version: 1,
        world: "run".into(),
    };
    let mut bytes = component(&real);
    crate::artifact::append_section(
        &mut bytes,
        "tembra:orb",
        &crate::artifact::encode_orb(&identity, claimed.prepared()),
    );
    let error = Artifact::decode(&bytes).err().unwrap();
    assert!(error.0.contains("export signatures"), "{error}");
    let packed = real
        .component_artifact(&component(&real), "example", 1, &Default::default())
        .unwrap();
    let decoded = Artifact::decode(&packed).unwrap();
    assert_eq!(decoded.contract, *real.prepared());
    assert_eq!(decoded.contract.describe(), real.describe());
}

#[test]
fn compiled_resource_only_imports_cannot_hide_their_provider_requirement() {
    let contract = contract(
        "package test:handle-checks; interface handles { resource handle; } interface values { get: func() -> u32; } world run { import handles; export values; }",
    );
    let mut bytes = component(&contract);
    contract.check_component_exports(&bytes).unwrap();
    let mut model = contract.prepared().model().clone();
    let Item::Interface(interface) = &mut model.imports[0].item else {
        panic!("expected an interface");
    };
    assert!(!interface.resources.is_empty());
    interface.resources.clear();
    let forged = PreparedContract::new(model).unwrap();
    let identity = Identity {
        name: "forged".into(),
        api_version: 1,
        world: "run".into(),
    };
    append(
        &mut bytes,
        "tembra:orb",
        &crate::artifact::encode_orb(&identity, &forged),
    );
    assert!(
        Artifact::decode(&bytes)
            .err()
            .unwrap()
            .0
            .contains("import signatures differ")
    );
}

#[test]
fn compiled_resource_identity_cannot_be_relabelled_in_artifact_metadata() {
    let contract = contract(
        "package test:identity; interface handles { resource handle; } interface values { get: func() -> u32; } world run { import handles; export values; }",
    );
    let binary = component(&contract);
    for change_owner in [false, true] {
        let mut model = contract.prepared().model().clone();
        let resource_id = model
            .types
            .iter()
            .position(|kind| matches!(kind, Kind::Resource(_)))
            .unwrap();
        let Kind::Resource(resource) = &mut model.types[resource_id] else {
            unreachable!("selected as a resource")
        };
        if change_owner {
            resource.interface = Some("other:identity/handles".into());
        } else {
            resource.name = Some("counterfeit".into());
        }
        // Claim an alias instead of a direct definition. This remains a structurally valid
        // model, so the binary verifier must reject its false nominal identity independently.
        let alias = model.types.len() as u32;
        model.types.push(Kind::Alias(Ty::Ref(resource_id as u32)));
        let Item::Interface(interface) = &mut model.imports[0].item else {
            panic!("expected the handles interface")
        };
        interface.resources.insert("handle".into(), alias);
        let forged = PreparedContract::new(model).unwrap();
        let mut bytes = binary.clone();
        append(
            &mut bytes,
            "tembra:orb",
            &crate::artifact::encode_orb(
                &Identity {
                    name: "forged".into(),
                    api_version: 1,
                    world: "run".into(),
                },
                &forged,
            ),
        );
        assert!(
            Artifact::decode(&bytes)
                .err()
                .unwrap()
                .0
                .contains("import signatures differ")
        );
    }
}

#[test]
fn compiled_resource_aliases_preserve_the_original_definition() {
    let contract = contract(
        r#"
            package test:aliases;
            interface handles { resource handle; }
            interface aliasing {
                use handles.{handle as renamed};
                inspect: func(value: borrow<renamed>) -> u32;
            }
            interface values { get: func() -> u32; }
            world run { import aliasing; export values; }
        "#,
    );
    let bytes = contract
        .component_artifact(&component(&contract), "aliases", 1, &Default::default())
        .unwrap();
    let artifact = Artifact::decode(&bytes).unwrap();
    let aliasing = artifact
        .contract
        .model()
        .imports
        .iter()
        .find_map(|entry| match &entry.item {
            Item::Interface(interface)
                if interface.contract.as_deref() == Some("test:aliases/aliasing") =>
            {
                Some(interface)
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(
        artifact
            .contract
            .resource_identity(Ty::Ref(aliasing.resources["renamed"])),
        Some(&ResourceIdentity {
            interface: Some("test:aliases/handles".into()),
            name: Some("handle".into()),
        })
    );
}

#[test]
fn compiled_imports_may_eliminate_unused_methods_but_cannot_change_retained_signatures() {
    let make = |methods: &str| {
        contract(&format!(
            "package test:retained; interface storage {{ {methods} }} interface values {{ read: func() -> u32; }} world run {{ import storage; export values; }}"
        ))
    };
    let declared =
        make("read: func(path: string) -> string; write: func(path: string, value: string);");
    let retained = make("read: func(path: string) -> string;");
    let artifact = declared
        .component_artifact(&component(&retained), "retained", 1, &Default::default())
        .unwrap();
    Artifact::decode(&artifact).unwrap();
    for changed in [
        "read: func(path: u32) -> string;",
        "read: func(path: string) -> u32;",
        "read: func(path: string) -> string; remove: func(path: string);",
    ] {
        assert!(
            declared
                .check_component_exports(&component(&make(changed)))
                .is_err()
        );
    }
}

#[test]
fn compiled_resource_imports_keep_handle_identity_and_function_kinds() {
    let make = |result: &str| {
        contract(&format!(
            "package test:resources; interface storage {{ resource folder; resource file {{ parent: func() -> {result}; }} }} interface values {{ read: func() -> u32; }} world run {{ import storage; export values; }}"
        ))
    };
    let declared = make("own<folder>");
    let artifact = declared
        .component_artifact(&component(&declared), "resources", 1, &Default::default())
        .unwrap();
    Artifact::decode(&artifact).unwrap();
    assert!(
        declared
            .check_component_exports(&component(&make("own<file>")))
            .is_err()
    );
}

#[test]
fn compiled_imports_may_eliminate_unused_resource_types() {
    let declared = contract(
        "package test:pruned; interface storage { resource unused; read: func() -> u32; } interface values { read: func() -> u32; } world run { import storage; export values; }",
    );
    let retained = contract(
        "package test:pruned; interface storage { read: func() -> u32; } interface values { read: func() -> u32; } world run { import storage; export values; }",
    );
    let bytes = declared
        .component_artifact(&component(&retained), "pruned", 1, &Default::default())
        .unwrap();
    Artifact::decode(&bytes).unwrap();
}

#[test]
fn compiled_resource_exports_are_verified_but_need_a_capability_transport() {
    let declared = contract(
        "package test:unsupported; interface handles { resource handle { read: func() -> u32; } } world run { export handles; }",
    );
    let bytes = declared
        .component_artifact(&component(&declared), "sessions", 1, &Default::default())
        .unwrap();
    let artifact = Artifact::decode(&bytes).unwrap();
    artifact.contract.check_resource_profile().unwrap();
    assert!(artifact.contract.check_value_profile().is_err());
    assert!(
        declared
            .source_artifact("export default {}", "sessions", 1)
            .is_err()
    );

    let nested = contract(
        "package test:unsupported; interface handles { resource handle; \
         open: func() -> option<own<handle>>; } world run { export handles; }",
    );
    let bytes = nested
        .component_artifact(&component(&nested), "nested", 1, &Default::default())
        .unwrap();
    let artifact = Artifact::decode(&bytes).unwrap();
    artifact.contract.check_resource_profile().unwrap();
    assert!(artifact.contract.check_value_profile().is_err());
}

/// Source Orbs admit a `stream<u8>` only as the whole result of an asynchronous freestanding
/// function; the data profile still refuses it, and a forged artifact is refused on decode.
#[test]
fn source_artifacts_admit_only_whole_async_byte_stream_results() {
    let world = |body: &str| {
        format!(
            "package test:streams@1.0.0; interface frames {{ {body} }} world orb {{ export frames; }}"
        )
    };
    // Bypass `package_source`, so only `decode` checks the profile.
    let forge = |contract: &Contract| {
        let identity = Identity {
            name: "orb".into(),
            api_version: 1,
            world: contract.prepared().world().to_owned(),
        };
        let mut forged = crate::artifact::COMPONENT_HEADER.to_vec();
        crate::artifact::append_section(
            &mut forged,
            "tembra:orb",
            &crate::artifact::encode_orb_roles(
                &identity,
                contract.prepared(),
                &ComponentRoles::default(),
            ),
        );
        crate::artifact::append_section(&mut forged, "tembra:source", b"globalThis.__tembraOrb={}");
        forged
    };
    for accepted in [
        "frames: async func(count: u32, label: string) -> stream<u8>; ping: func() -> u32;",
        "type bytes = stream<u8>; frames: async func() -> bytes;",
    ] {
        let contract = contract(&world(accepted));
        let bytes = contract
            .source_artifact("globalThis.__tembraOrb={}", "orb", 1)
            .unwrap();
        assert!(Artifact::decode(&bytes).is_ok(), "{accepted}");
        assert!(Artifact::decode(&forge(&contract)).is_ok(), "{accepted}");
        assert!(
            contract.prepared().check_value_profile().is_err(),
            "{accepted}"
        );
    }
    let refused = [
        "frames: func() -> stream<u8>;",
        "frames: async func(input: stream<u8>) -> u32;",
        "frames: async func() -> list<stream<u8>>;",
        "frames: async func() -> option<stream<u8>>;",
        "frames: async func() -> result<stream<u8>, string>;",
        "frames: async func() -> tuple<stream<u8>, u32>;",
        "frames: async func() -> stream<u32>;",
        "frames: async func() -> stream;",
        "frames: async func() -> future<u8>;",
        "resource session { frames: async func() -> stream<u8>; }",
    ];
    for shape in refused {
        let contract = contract(&world(shape));
        assert!(
            contract
                .source_artifact("globalThis.__tembraOrb={}", "orb", 1)
                .is_err(),
            "{shape}"
        );
        assert!(Artifact::decode(&forge(&contract)).is_err(), "{shape}");
    }
}

/// A source Orb's import admits a `stream<u8>` only as the whole result of an asynchronous
/// freestanding function, under exactly the export rule; the data import profile, which data
/// ports keep, still refuses it.
#[test]
fn source_imports_admit_only_whole_async_byte_stream_results() {
    const BINDING: &str = "test:streams/frames@1.0.0";
    let world = |body: &str| {
        format!(
            "package test:streams@1.0.0; interface frames {{ {body} }} \
             interface probe {{ ping: func() -> u32; }} \
             world orb {{ import frames; export probe; }}"
        )
    };
    for accepted in [
        "frames: async func(count: u32, label: string, seed: u64) -> stream<u8>; ping: func() -> u32;",
        "type bytes = stream<u8>; frames: async func() -> bytes;",
    ] {
        let contract = contract(&world(accepted));
        let prepared = contract.prepared();
        prepared.check_import_source_profile(BINDING).unwrap();
        assert!(
            prepared.check_import_value_profile(BINDING).is_err(),
            "{accepted}"
        );
        // Packaging profiles exports only; the import is checked when it is bound.
        contract
            .source_artifact("globalThis.__tembraOrb={}", "orb", 1)
            .unwrap();
    }
    for refused in [
        "frames: func() -> stream<u8>;",
        "frames: async func(input: stream<u8>) -> u32;",
        "frames: async func() -> list<stream<u8>>;",
        "frames: async func() -> option<stream<u8>>;",
        "frames: async func() -> result<stream<u8>, string>;",
        "frames: async func() -> tuple<stream<u8>, u32>;",
        "frames: async func() -> stream<u32>;",
        "frames: async func() -> stream;",
        "frames: async func() -> future<u8>;",
        "frames: async func() -> future<stream<u8>>;",
        "resource session { frames: async func() -> stream<u8>; }",
        "resource session; open: async func() -> session;",
    ] {
        let contract = contract(&world(refused));
        assert!(
            contract
                .prepared()
                .check_import_source_profile(BINDING)
                .is_err(),
            "{refused}"
        );
    }
    assert!(
        contract(&world("ping: func() -> u32;"))
            .prepared()
            .check_import_source_profile("test:streams/missing@1.0.0")
            .is_err()
    );
}

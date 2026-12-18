use super::*;
use std::collections::BTreeSet;

fn import(contract: &str, provider: &str) -> HostImport {
    HostImport {
        binding: contract.into(),
        contract: contract.into(),
        provider: provider.into(),
    }
}

#[test]
#[cfg(feature = "authoring")]
fn explicit_network_and_http_denials_are_refused_including_ingress_types() {
    for (name, export) in [
        ("wasi:sockets/types@0.3.0", ""),
        ("wasi:sockets/ip-name-lookup@0.3.0", ""),
        ("wasi:http/types@0.3.0", ""),
        ("wasi:http/client@0.3.0", ""),
        ("wasi:http/types@0.3.0", "export wasi:http/handler@0.3.0;"),
    ] {
        let wit = format!("package example:permissions; world app {{ import {name}; {export} }}");
        let contract = Contract::from_source("permissions.wit", &wit, Some("app")).unwrap();
        let error = contract
            .prepared()
            .providers_with_denials(
                &Default::default(),
                &Grants::default(),
                &[name.into()].into(),
            )
            .unwrap_err();
        assert_eq!(error.reason, "wit_binding");
        assert!(error.message.contains("only wasi:filesystem"), "{error}");
        assert!(error.message.contains(name), "{error}");
    }
}

#[test]
fn declared_imports_never_supply_their_own_authority() {
    for (contract, provider) in [
        ("wasi:filesystem/types@0.3.0", "files"),
        ("wasi:filesystem/preopens@0.3.0", "files"),
        ("wasi:sockets/types@0.3.0", "tcp"),
    ] {
        let error = Grants::default()
            .check(
                &[import(contract, provider)],
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
            )
            .unwrap_err();
        assert_eq!(error.code, tembra_core::Code::Forbidden);
        assert_eq!(error.reason, "orb_grant");
    }
    assert!(
        Grants {
            system: [SystemCapability::Clocks].into(),
            ..Default::default()
        }
        .check(
            &[import("wasi:clocks/system-clock@0.3.0", "clocks")],
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeSet::new()
        )
        .is_ok()
    );
    let error = Grants::default()
        .check(
            &[import("wasi:http/types@0.3.0", "http")],
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeSet::new(),
        )
        .unwrap_err();
    assert_eq!(error.code, tembra_core::Code::Forbidden);
    assert_eq!(error.reason, "orb_grant");
}

#[test]
fn cli_authority_never_implies_process_execution_or_other_host_capabilities() {
    let grants = Grants {
        system: [SystemCapability::Cli].into(),
        ..Default::default()
    };
    for interface in [
        "wasi:cli/environment@0.3.0",
        "wasi:cli/stdin@0.3.0",
        "wasi:cli/stdout@0.3.0",
        "wasi:cli/stderr@0.3.0",
        "wasi:cli/exit@0.3.0",
    ] {
        grants.check_component_import(interface, false).unwrap();
    }
    for interface in [
        "wasi:filesystem/types@0.3.0",
        "wasi:sockets/types@0.3.0",
        "wasi:http/client@0.3.0",
        "wasi:clocks/system-clock@0.3.0",
        "wasi:random/random@0.3.0",
    ] {
        let error = grants.check_component_import(interface, false).unwrap_err();
        assert_eq!(error.code, tembra_core::Code::Forbidden, "{interface}");
        assert_eq!(error.reason, "orb_grant", "{interface}");
    }
    // The CLI namespace is an allowlist, not authority for arbitrary host operations.
    // These are deliberately unknown imports, not supported WASI process interfaces.
    for interface in ["wasi:cli/spawn@0.3.0", "wasi:process/spawn@0.3.0"] {
        let error = grants.check_component_import(interface, false).unwrap_err();
        assert_eq!(error.code, tembra_core::Code::Unsupported, "{interface}");
        assert_eq!(error.reason, "wasi_contract", "{interface}");
    }
}

/// `host_serves` is the import check's own rule: an interface it names is one the check admits
/// under a grant, whatever the version written, and refuses only for want of that grant; one it
/// does not name, an interface a component exports instead, an unstable one or one of another
/// package, the check refuses as unsupported.
#[test]
fn a_host_serves_the_interfaces_the_import_check_admits() {
    for interface in [
        "wasi:clocks/monotonic-clock@0.3.0",
        "wasi:clocks/system-clock@0.3.0",
        "wasi:random/insecure@0.3.0",
        "wasi:cli/terminal-stderr@0.3.0",
        "wasi:filesystem/preopens@0.3.0",
        "wasi:sockets/ip-name-lookup@0.3.0",
        "wasi:http/types@0.3.0",
        "wasi:http/client@0.3.0",
        "wasi:http/client@0.3.1",
    ] {
        assert!(host_serves(interface), "{interface}");
        let error = Grants::default()
            .check_component_import(interface, false)
            .unwrap_err();
        assert_eq!(error.code, tembra_core::Code::Forbidden, "{interface}");
        assert_eq!(error.reason, "orb_grant", "{interface}");
    }
    for interface in [
        "wasi:cli/run@0.3.0",
        "wasi:http/handler@0.3.0",
        "wasi:clocks/timezone@0.3.0",
        "wasi:keyvalue/store@0.3.0",
    ] {
        assert!(!host_serves(interface), "{interface}");
        let error = Grants::default()
            .check_component_import(interface, false)
            .unwrap_err();
        assert_eq!(error.code, tembra_core::Code::Unsupported, "{interface}");
        assert_eq!(error.reason, "wasi_contract", "{interface}");
    }
}

#[test]
fn filesystem_grants_require_real_providers_imports_and_distinct_normalized_mounts() {
    let providers = BTreeSet::from(["files".into()]);
    let imports = [import("wasi:filesystem/preopens@0.3.0", "files")];
    let grant = FilesystemGrant {
        provider: "files".into(),
        mount: "/data".into(),
        writable: false,
    };
    let mut grants = Grants {
        filesystem: vec![grant.clone()],
        ..Grants::default()
    };
    assert!(
        grants
            .check(&imports, &providers, &BTreeSet::new(), &BTreeSet::new())
            .is_ok()
    );
    assert_eq!(
        grants
            .check(
                &imports,
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new()
            )
            .unwrap_err()
            .reason,
        "host_provider"
    );
    assert_eq!(
        grants
            .check(&[], &providers, &BTreeSet::new(), &BTreeSet::new())
            .unwrap_err()
            .reason,
        "wit_import"
    );
    for mount in [
        "data",
        "/",
        "/data/",
        "/data/../secret",
        "/data/./secret",
        "/data//secret",
    ] {
        grants.filesystem[0].mount = mount.into();
        assert_eq!(
            grants
                .check(&imports, &providers, &BTreeSet::new(), &BTreeSet::new())
                .unwrap_err()
                .reason,
            "filesystem_mount",
            "{mount}"
        );
    }
    grants.filesystem = vec![grant.clone(), grant];
    assert_eq!(
        grants
            .check(&imports, &providers, &BTreeSet::new(), &BTreeSet::new())
            .unwrap_err()
            .reason,
        "filesystem_mount"
    );
}

#[test]
fn network_grants_are_checked_against_the_selected_import_and_provider() {
    let providers = BTreeSet::from(["tcp".into()]);
    let imports = [import("wasi:sockets/types@0.3.0", "tcp")];
    let grants = Grants {
        network: vec![NetworkGrant {
            provider: "tcp".into(),
            connect: vec!["127.0.0.1:8080".parse().unwrap()],
            ..Default::default()
        }],
        ..Grants::default()
    };
    assert!(
        grants
            .check(&imports, &BTreeSet::new(), &providers, &BTreeSet::new())
            .is_ok()
    );
    assert_eq!(
        grants
            .check(
                &imports,
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new()
            )
            .unwrap_err()
            .reason,
        "host_provider"
    );
    assert_eq!(
        grants
            .check(&[], &BTreeSet::new(), &providers, &BTreeSet::new())
            .unwrap_err()
            .reason,
        "wit_import"
    );
}

#[test]
#[cfg(feature = "authoring")]
fn all_pinned_wasi_imports_resolve_and_require_explicit_capabilities() {
    let source = "package example:wasi; world app { include wasi:cli/imports@0.3.0; import wasi:http/client@0.3.0; }";
    let contract = Contract::from_source("wasi.wit", source, Some("app")).unwrap();
    let grants = Grants {
        filesystem: vec![FilesystemGrant {
            provider: "files".into(),
            mount: "/data".into(),
            writable: false,
        }],
        network: vec![NetworkGrant {
            provider: "net".into(),
            resolve: true,
            ..Default::default()
        }],
        http: vec![HttpGrant {
            provider: "web".into(),
            origins: vec!["https://example.com".into()],
        }],
        system: [
            SystemCapability::Clocks,
            SystemCapability::Random,
            SystemCapability::Cli,
        ]
        .into(),
    };
    let bindings = contract.providers(&Default::default(), &grants).unwrap();
    let plan = contract.plan("standard", 1, &bindings).unwrap();
    let filesystem = ["files".into()].into();
    let network = ["net".into(), "web".into()].into();
    grants
        .check(&plan.host_imports, &filesystem, &network, &network)
        .unwrap();
    for category in [
        SystemCapability::Clocks,
        SystemCapability::Random,
        SystemCapability::Cli,
    ] {
        let mut restricted = grants.clone();
        restricted.system.remove(&category);
        let error = restricted
            .check(&plan.host_imports, &filesystem, &network, &network)
            .unwrap_err();
        assert_eq!(error.code, tembra_core::Code::Forbidden, "{category:?}");
    }
    for package in ["clocks", "random", "filesystem", "sockets", "cli", "http"] {
        assert!(
            plan.host_imports
                .iter()
                .any(|import| import.contract.starts_with(&format!("wasi:{package}/"))),
            "{package}"
        );
    }
}

#[test]
#[cfg(feature = "authoring")]
fn a_dns_only_world_can_select_a_network_provider_without_a_tcp_grant() {
    let contract = Contract::from_source(
        "dns.wit",
        "package example:dns; world app { import wasi:sockets/ip-name-lookup@0.3.0; }",
        None,
    )
    .unwrap();
    let grants = Grants {
        network: vec![NetworkGrant {
            provider: "net".into(),
            resolve: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    let bindings = contract.providers(&Default::default(), &grants).unwrap();
    let plan = contract.plan("dns", 1, &bindings).unwrap();
    grants
        .check(
            &plan.host_imports,
            &Default::default(),
            &["net".into()].into(),
            &BTreeSet::new(),
        )
        .unwrap();
}

#[test]
fn metadata_requests_reject_unknown_control_fields_and_preserve_error_codes() {
    let contract = PreparedContract::new(Model {
        world: "empty".into(),
        package: Some("example:empty".into()),
        types: vec![],
        imports: vec![],
        exports: vec![],
    })
    .unwrap();
    for packet in [
        r#"{"kind":"describe","source":"unexpected"}"#,
        r#"{"kind":"install","name":"empty","apiVersion":1,"grants":{"network":[],"allowEverything":true}}"#,
        // Value checks and per-method lookups go through bound slots, not metadata requests.
        r#"{"kind":"bind","binding":"x","method":"y","exports":true}"#,
        r#"{"kind":"arguments","binding":"x","method":"y","value":[]}"#,
        r#"{"kind":"import-method","binding":"x","method":"y"}"#,
        r#"{"kind":"plan","name":"empty","apiVersion":1,"bindings":{}}"#,
    ] {
        let response: serde_json::Value = serde_json::from_str(&contract.request(packet)).unwrap();
        assert_eq!(response["error"]["code"], "invalid");
        assert_eq!(response["error"]["reason"], "wit_contract");
    }
}

#[test]
fn http_grants_require_host_providers_without_granting_raw_sockets() {
    let grant = HttpGrant {
        provider: "web".into(),
        origins: vec!["https://EXAMPLE.com:443".into(), "http://[::1]:8000".into()],
    };
    let grants = Grants {
        http: vec![grant],
        ..Default::default()
    };
    let imports = [
        import("wasi:http/client@0.3.0", "web"),
        import("wasi:http/types@0.3.0", "web"),
    ];
    let web = BTreeSet::from(["web".to_owned()]);
    grants
        .check(&imports, &BTreeSet::new(), &BTreeSet::new(), &web)
        .unwrap();
    // A socket import is authorized by network grants only, never by an HTTP grant.
    assert!(
        grants
            .check(
                &[import("wasi:sockets/types@0.3.0", "web")],
                &BTreeSet::new(),
                &web,
                &web,
            )
            .is_err()
    );
    // HTTP grants name the HTTP registry; a network provider of the same name is not one.
    assert_eq!(
        grants
            .check(&imports, &BTreeSet::new(), &web, &BTreeSet::new())
            .unwrap_err()
            .reason,
        "host_provider"
    );
}

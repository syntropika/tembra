//! The kernel's rules on what an Orb declares, as public functions: the kernel checks them when it
//! installs an Orb and acquires an object, and the `#[tembra::orb]` macro checks the same ones at
//! `cargo check`, through tembra-contracts.
use tembra_core::{
    HOST_PRINCIPAL, Lifetime, RESERVED_MEMBERS, admits_linger, admits_principal, reserved_member,
    valid_version,
};

#[test]
fn reserved_members_are_the_members_every_reference_has() {
    for member in RESERVED_MEMBERS {
        assert!(reserved_member(member), "{member}");
    }
    for member in ["read", "Then", "released", ""] {
        assert!(!reserved_member(member), "{member}");
    }
}

#[test]
fn versions_start_at_one() {
    assert!(!valid_version(0));
    assert!(valid_version(1));
    assert!(valid_version(u32::MAX));
}

#[test]
fn a_host_lifetime_object_never_lingers_and_belongs_to_the_host() {
    assert!(admits_linger(Lifetime::Host, 0));
    assert!(!admits_linger(Lifetime::Host, 5));
    assert!(admits_linger(Lifetime::Referenced, 5));
    assert!(admits_principal(Lifetime::Host, HOST_PRINCIPAL));
    assert!(!admits_principal(Lifetime::Host, "alice"));
    assert!(admits_principal(Lifetime::Referenced, "alice"));
}

#[test]
fn permission_commit_requires_its_prepared_program() {
    use tembra_core::{Host, Orb};
    let host = Host::new();
    let mut orb = Orb::new("plugin", 1);
    orb.isolated = true;
    let installed = host.prepare(vec![orb.clone()], vec![]).unwrap();
    host.commit(installed.id, vec![]).unwrap();
    let pending = host.prepare_permissions(orb).unwrap();
    assert!(
        host.gate_orbs(pending.id, &[installed.orbs[0].owner])
            .unwrap()
    );
    assert_eq!(
        host.commit(pending.id, vec![]).unwrap_err().reason,
        "program_phase"
    );
    let program = host.reload_registered_scopes(pending.id, 1000).unwrap();
    assert!(host.reload_registered_scopes(pending.id, 1000).is_err());
    assert!(host.commit(pending.id, vec![]).is_err());
    assert_eq!(host.version(), installed.code_version);
    host.abort_program(program).unwrap();
}

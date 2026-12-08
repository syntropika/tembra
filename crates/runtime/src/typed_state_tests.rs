//! Guarded patches retain the runtime's one validation and adoption path.
use crate::{Code, Error, Host, Orb, Reference, Result, Service, State};
use futures::{FutureExt, executor::LocalPool};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use tembra_contracts::Ty;

#[path = "typed_state_fixture.rs"]
mod fixture;
use fixture::contract;

/// Keep the root fields unless their explicit change cases replace them.
fn patch() -> Value {
    json!({"count":{"tag":"keep"},"items":{"tag":"keep"}})
}

/// Execute one local patch call through a real admitted invocation.
fn call(
    pool: &mut LocalPool,
    host: &Host,
    reference: &Rc<Reference>,
    method: &'static str,
    revision: u64,
    patch: Value,
) -> Result<Value> {
    let reference = reference.clone();
    pool.run_until(host.root("host", move |context| {
        async move { reference.call(&context, method, (revision, patch)).await }.boxed_local()
    }))
}

#[test]
fn guarded_patches_validate_once_and_keep_retained_snapshots_immutable() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let checks = Rc::new(Cell::new(0));
    let kept: Rc<RefCell<Option<State<Value>>>> = Rc::default();
    let service = Service::new("counter", {
        let checks = checks.clone();
        let kept = kept.clone();
        move |declaration| {
            let contract = contract(Ty::U32, 1);
            let checks = checks.clone();
            let state = declaration.typed_state(
                json!({"count":0,"items":[1,2,3]}),
                contract.clone(),
                move |value| {
                    checks.set(checks.get() + 1);
                    if value["count"] == 9 {
                        return Err(Error::invalid("author_refusal", "count was refused"));
                    }
                    Ok(())
                },
            )?;
            *kept.borrow_mut() = Some(state.clone());
            Ok((state, contract))
        }
    })
    .method(
        "patch",
        |environment, context, (revision, patch): (u64, Value)| async move {
            Ok((*environment
                .0
                .apply_typed_patch_at(&context, revision, &environment.1, patch)?)
            .clone())
        },
    )
    .method(
        "wrong-schema",
        |environment, context, (revision, patch): (u64, Value)| async move {
            Ok((*environment.0.apply_typed_patch_at(
                &context,
                revision,
                &contract(Ty::String, 1),
                patch,
            )?)
            .clone())
        },
    )
    .method(
        "wrong-version",
        |environment, context, (revision, patch): (u64, Value)| async move {
            Ok((*environment.0.apply_typed_patch_at(
                &context,
                revision,
                &contract(Ty::U32, 2),
                patch,
            )?)
            .clone())
        },
    )
    .method(
        "cancel",
        |environment, context, (revision, patch): (u64, Value)| async move {
            context.cancel()?;
            assert_eq!(
                environment
                    .0
                    .apply_typed_patch_at(&context, revision, &environment.1, patch)
                    .unwrap_err()
                    .code,
                Code::Cancelled
            );
            Ok(Value::Null)
        },
    );
    host.install(vec![Orb::new("patch", 1).service(service)])
        .unwrap();
    let reference = Rc::new(host.get("counter", vec!["main".into()], "host").unwrap());
    pool.run_until(reference.ready()).unwrap();
    let state = kept.borrow().clone().unwrap();
    let old = state.value().unwrap();
    checks.set(0);
    let mut valid = patch();
    valid["items"] = json!({"tag":"update","val":[{"index":1,"value":7}]});
    assert_eq!(
        call(&mut pool, &host, &reference, "patch", 0, valid).unwrap(),
        json!({"count":0,"items":[1,7,3]})
    );
    assert_eq!(checks.get(), 1);
    assert_eq!(*old, json!({"count":0,"items":[1,2,3]}));
    let committed = state.value().unwrap();
    for (method, revision, change) in [
        ("patch", 0, Value::Null),
        ("wrong-schema", 1, patch()),
        ("wrong-version", 1, patch()),
        (
            "patch",
            1,
            json!({"count":{"tag":"keep"},"items":{"tag":"update","val":[{"index":3,"value":1}]}}),
        ),
        (
            "patch",
            1,
            json!({"count":{"tag":"keep"},"items":{"tag":"update","val":[{"index":0,"value":1},{"index":0,"value":2}]}}),
        ),
        (
            "patch",
            1,
            json!({"count":{"tag":"set","val":"not u32"},"items":{"tag":"keep"}}),
        ),
    ] {
        assert!(call(&mut pool, &host, &reference, method, revision, change).is_err());
        assert_eq!(checks.get(), 1);
        assert!(Rc::ptr_eq(&state.value().unwrap(), &committed));
        assert_eq!(state.snapshot().unwrap().revision, 1);
    }
    let mut refused = patch();
    refused["count"] = json!({"tag":"set","val":9});
    assert_eq!(
        call(&mut pool, &host, &reference, "patch", 1, refused)
            .unwrap_err()
            .reason,
        "author_refusal"
    );
    assert_eq!(checks.get(), 2);
    assert!(Rc::ptr_eq(&state.value().unwrap(), &committed));
    assert_eq!(
        call(&mut pool, &host, &reference, "cancel", 1, Value::Null).unwrap(),
        Value::Null
    );
    assert_eq!(checks.get(), 2);
    assert!(Rc::ptr_eq(&state.value().unwrap(), &committed));
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn guarded_patches_require_typed_retained_state_and_its_own_invocation() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    let kept: Rc<RefCell<Option<State<Value>>>> = Rc::default();
    let typed = Service::new("typed", {
        let kept = kept.clone();
        move |declaration| {
            let state = declaration.typed_state(
                json!({"count":0,"items":[1]}),
                contract(Ty::U32, 1),
                |_| Ok(()),
            )?;
            *kept.borrow_mut() = Some(state.clone());
            Ok(state)
        }
    })
    .method("read", |state, _, (): ()| async move {
        Ok((*state.value()?).clone())
    });
    let untyped = Service::new("untyped", |declaration| {
        declaration.internal_state(json!({"items":"invalid typed shape"}), 1, |_| Ok(()))
    })
    .method(
        "patch",
        |state, context, (revision, patch): (u64, Value)| async move {
            Ok(
                (*state.apply_typed_patch_at(&context, revision, &contract(Ty::U32, 1), patch)?)
                    .clone(),
            )
        },
    )
    .method(
        "foreign",
        move |_, context, (revision, patch): (u64, Value)| {
            let state = kept.borrow().clone().unwrap();
            async move {
                Ok((*state.apply_typed_patch_at(
                    &context,
                    revision,
                    &contract(Ty::U32, 1),
                    patch,
                )?)
                .clone())
            }
        },
    );
    host.install(vec![Orb::new("guards", 1).service(typed).service(untyped)])
        .unwrap();
    let typed = Rc::new(host.get("typed", vec!["main".into()], "host").unwrap());
    let untyped = Rc::new(host.get("untyped", vec!["main".into()], "host").unwrap());
    pool.run_until(typed.ready()).unwrap();
    pool.run_until(untyped.ready()).unwrap();
    assert_eq!(
        call(&mut pool, &host, &untyped, "patch", 0, Value::Null)
            .unwrap_err()
            .code,
        Code::Conflict
    );
    let foreign = call(&mut pool, &host, &untyped, "foreign", 0, Value::Null).unwrap_err();
    assert_eq!(foreign.code, Code::Forbidden);
    assert_eq!(foreign.reason, "state_owner");
    assert_eq!(
        *typed.state::<Value>().unwrap().value().unwrap(),
        json!({"count":0,"items":[1]})
    );
    assert_eq!(untyped.state::<Value>().err().unwrap().reason, "state");
    assert_eq!(untyped.state_snapshot().unwrap_err().reason, "state");
    typed.release().unwrap();
    untyped.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

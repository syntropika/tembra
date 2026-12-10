#[path = "support/state.rs"]
mod fixtures;

use futures::{FutureExt, executor::LocalPool};
use std::{cell::RefCell, rc::Rc};
use tembra::{Host, Orb, Service};

#[test]
fn selections_cache_equal_values_and_reference_release_detaches_observers() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![
        Orb::new("state", 1).service(
            Service::new("state", |self_| fixtures::state(&self_, 0, ""))
                .state::<fixtures::Counter>(fixtures::contract())
                .method("set", |state, ctx, value: i32| async move {
                    state.update(&ctx, |next| *next = fixtures::Counter::new(value, ""))?;
                    Ok(())
                }),
        ),
    ])
    .unwrap();
    let reference = Rc::new(host.get("state", vec!["main".into()], "alice").unwrap());
    pool.run_until(reference.ready()).unwrap();
    let selected = reference
        .state::<fixtures::Counter>()
        .unwrap()
        .select(|value| Ok(value.count % 2));
    let seen = Rc::new(RefCell::new(Vec::new()));
    let captured = seen.clone();
    let observation = selected
        .subscribe(move |value| {
            captured.borrow_mut().push(*value);
            Ok(())
        })
        .unwrap();
    let first = selected.value().unwrap();
    for value in [2, 3, 5, 6] {
        pool.run_until(host.root("alice", {
            let reference = reference.clone();
            move |ctx| {
                async move { reference.call::<_, ()>(&ctx, "set", value).await }.boxed_local()
            }
        }))
        .unwrap();
        if value == 2 {
            assert!(Rc::ptr_eq(&first, &selected.value().unwrap()));
        }
    }
    assert_eq!(*seen.borrow(), [0, 1, 0]);
    reference.release().unwrap();
    assert!(selected.value().is_err());
    observation.detach();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn observer_errors_never_revert_adopted_state() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![
        Orb::new("state", 1).service(
            Service::new("state", |self_| fixtures::state(&self_, 0, ""))
                .state::<fixtures::Counter>(fixtures::contract())
                .method("set", |state, ctx, value: i32| async move {
                    state.update(&ctx, |next| *next = fixtures::Counter::new(value, ""))?;
                    Ok(())
                }),
        ),
    ])
    .unwrap();
    let reference = Rc::new(host.get("state", vec!["main".into()], "alice").unwrap());
    pool.run_until(reference.ready()).unwrap();
    let state = reference.state::<fixtures::Counter>().unwrap();
    let _observation = state
        .subscribe(|value| {
            if value.count == 0 {
                Ok(())
            } else {
                Err(tembra::Error::invalid("observer", "failed"))
            }
        })
        .unwrap();
    pool.run_until(host.root("alice", {
        let reference = reference.clone();
        move |ctx| async move { reference.call::<_, ()>(&ctx, "set", 7_i32).await }.boxed_local()
    }))
    .unwrap();
    assert_eq!(state.value().unwrap().count, 7);
    assert_eq!(host.errors()[0].reason, "observer");
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

#[test]
fn a_failed_selection_notifies_error_observers_and_recovers_an_equal_value() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![
        Orb::new("state", 1).service(
            Service::new("state", |self_| fixtures::state(&self_, 0, ""))
                .state::<fixtures::Counter>(fixtures::contract())
                .method("set", |state, ctx, value: i32| async move {
                    state.update(&ctx, |next| *next = fixtures::Counter::new(value, ""))?;
                    Ok(())
                }),
        ),
    ])
    .unwrap();
    let reference = Rc::new(host.get("state", vec!["main".into()], "alice").unwrap());
    pool.run_until(reference.ready()).unwrap();
    let selected = reference
        .state::<fixtures::Counter>()
        .unwrap()
        .select(|value| {
            if value.count == 1 {
                Err(tembra::Error::invalid("projection", "failed"))
            } else {
                Ok(value.count % 2)
            }
        });
    let seen = Rc::new(RefCell::new(Vec::new()));
    let errors = Rc::new(RefCell::new(Vec::new()));
    let observing = selected
        .subscribe_with_error(
            {
                let seen = seen.clone();
                move |value| {
                    seen.borrow_mut().push(*value);
                    Ok(())
                }
            },
            {
                let errors = errors.clone();
                move |error| errors.borrow_mut().push(error.reason.clone())
            },
        )
        .unwrap();
    let quiet = Rc::new(RefCell::new(Vec::new()));
    let _observation = selected
        .subscribe({
            let quiet = quiet.clone();
            move |value| {
                quiet.borrow_mut().push(*value);
                Ok(())
            }
        })
        .unwrap();

    for value in [1, 2] {
        pool.run_until(host.root("alice", {
            let reference = reference.clone();
            move |ctx| {
                async move { reference.call::<_, ()>(&ctx, "set", value).await }.boxed_local()
            }
        }))
        .unwrap();
    }
    assert_eq!(*errors.borrow(), ["projection"]);
    assert_eq!(*seen.borrow(), [0, 0]);
    assert_eq!(*quiet.borrow(), [0]);
    let reported = host.errors();
    assert_eq!(reported.len(), 2);
    assert!(reported.iter().all(|error| error.reason == "projection"));
    observing.detach();
    reference.release().unwrap();
    pool.run_until(host.close()).unwrap();
}

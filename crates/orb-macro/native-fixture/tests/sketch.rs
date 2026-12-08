//! Serde tags, renames and flattening leave the typed WIT state shape unchanged.
use futures::{FutureExt, executor::LocalPool};
use serde_json::{Value, json};
use std::rc::Rc;
use tembra::{Host, WitState};
use tembra_orb_native_fixture::sketch;

const PAD: &str = "calculator::example:sketch/pad@1.0.0";

/// The state keeps the circle and its scale, the method reads both back, and so does the host.
#[test]
fn serde_attributes_do_not_change_typed_state_shape() {
    let mut pool = LocalPool::new();
    let host = Host::new(pool.spawner());
    host.install(vec![sketch::orb().unwrap()]).unwrap();
    let pad = Rc::new(host.get(PAD, vec!["main".into()], "host").unwrap());
    pool.run_until(pad.ready()).unwrap();
    let called = pad.clone();
    let answer = pool
        .run_until(host.root("host", move |context| {
            async move {
                called
                    .call_portable::<_, Value>(&context, "circle", json!([1.5, 0.25]))
                    .await
            }
            .boxed_local()
        }))
        .unwrap();
    assert_eq!(answer, json!([1.5, 0.25]));
    assert_eq!(
        pad.state::<sketch::pad::Sketch>()
            .unwrap()
            .value()
            .unwrap()
            .encode()
            .unwrap(),
        json!({ "shape": { "tag": "circle", "val": { "radius": 1.5 } }, "size": { "scale": 0.25 } })
    );
}

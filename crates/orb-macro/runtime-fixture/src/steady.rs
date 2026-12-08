/// Implements `example:counter/counter@1.0.0` from the WIT state example's generated contract.
/// Its own state copies the consumed data locally, alongside a root resource and the context.
#[cfg_attr(
    feature = "no-std",
    tembra::orb(
        package = "example:steady@1.0.0",
        wit = "../../../examples/rust-orb-state/counter/contract",
        context,
        no_std
    )
)]
#[cfg_attr(
    not(feature = "no-std"),
    tembra::orb(
        package = "example:steady@1.0.0",
        wit = "../../../examples/rust-orb-state/counter/contract",
        context
    )
)]
pub mod steady {
    use core::cell::Cell;

    /// How many additions the Orb's counters made, a resource of the root.
    #[resource]
    pub struct Additions {
        pub made: Cell<u32>,
    }

    impl Additions {
        #[open]
        pub fn open() -> Additions {
            Additions { made: Cell::new(0) }
        }
    }

    pub mod counting {
        use super::{Additions, context, counter};
        use alloc::{
            format,
            string::{String, ToString},
        };

        /// The consumed counter's data in this Orb's own state schema.
        #[derive(Default, serde::Serialize, serde::Deserialize)]
        pub struct SavedCount {
            pub total: i64,
            pub steps: u32,
        }

        /// The count of one counter object, kept by the kernel.
        #[state]
        #[derive(Default, serde::Serialize, serde::Deserialize)]
        pub struct Kept {
            pub count: SavedCount,
        }

        /// The counter of the consumed contract.
        #[service("example:counter/counter@1.0.0")]
        pub struct Counter;

        impl Counter {
            pub fn add(by: i64) -> Result<counter::Count, String> {
                let principal = context::principal().map_err(|error| error.to_string())?;
                if principal == "mallory" {
                    return Err(format!("{principal} may not count"));
                }
                Additions::with(|additions| additions.made.set(additions.made.get() + 1))
                    .map_err(|error| error.to_string())?;
                Kept::update(|kept| {
                    kept.count.total += by;
                    kept.count.steps += 1;
                })
                .map_err(|error| error.to_string())?;
                let kept = Kept::read().map_err(|error| error.to_string())?;
                Ok(counter::Count {
                    total: kept.count.total,
                    steps: kept.count.steps,
                })
            }

            pub fn read() -> counter::Count {
                let count = Kept::read().expect("a call of the owner reads it").count;
                counter::Count {
                    total: count.total,
                    steps: count.steps,
                }
            }
        }
    }
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::steady;
    use crate::native::{call, hosting, ready};
    use serde_json::json;
    use tembra::WitState;

    /// Natively too, each object keeps its count through the local state schema while methods
    /// use the consumed contract and context refuses `mallory`.
    #[test]
    fn a_wit_state_contract_is_consumed_natively() {
        let (mut pool, host) = hosting(steady::orb().unwrap());
        let counter = ready(&mut pool, &host, "example:counter/counter@1.0.0");
        let mut add = |principal: &str, by: i64| {
            call(&mut pool, &host, &counter, principal, "add", json!([by]))
        };
        let ok =
            |total: i64, steps: u32| json!({"tag": "ok", "val": {"total": total, "steps": steps}});
        assert_eq!(add("alice", 2), ok(2, 1));
        assert_eq!(add("alice", 3), ok(5, 2));
        assert_eq!(
            add("mallory", 1),
            json!({"tag": "err", "val": "mallory may not count"})
        );
        assert_eq!(
            call(&mut pool, &host, &counter, "alice", "read", json!([])),
            json!({"total": 5, "steps": 2})
        );
        assert_eq!(
            counter
                .state::<steady::counting::Kept>()
                .unwrap()
                .value()
                .unwrap()
                .encode()
                .unwrap(),
            json!({"count": {"total": 5, "steps": 2}})
        );
        counter.release().unwrap();
        pool.run_until(host.close()).unwrap();
        assert!(host.errors().is_empty(), "{:?}", host.errors());
    }
}

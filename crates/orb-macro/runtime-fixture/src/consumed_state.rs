/// Keeps the record, variant, enum and flags of `example:catalog/entries@1.0.0` in its state. The
/// world imports the interface for its types only. The state's interface `use`s each type, and both
/// builds hold the bindings' type itself.
#[cfg_attr(
    feature = "no-std",
    tembra::orb(
        package = "example:archive@1.0.0",
        wit = "catalog",
        import = "example:catalog/entries@1.0.0",
        no_std
    )
)]
#[cfg_attr(
    not(feature = "no-std"),
    tembra::orb(
        package = "example:archive@1.0.0",
        wit = "catalog",
        import = "example:catalog/entries@1.0.0"
    )
)]
pub mod archive {
    pub mod shelf {
        use super::entries;
        use alloc::string::{String, ToString};
        use alloc::vec::Vec;

        /// The author's cursor, also named like a helper in the state protocol.
        #[derive(Default)]
        pub struct Cursor {
            pub revision: u64,
        }

        /// A status shared by the public service and state.
        #[derive(Default)]
        pub enum WatchStatus {
            #[default]
            Starting,
            Watching { revision: u64 },
        }

        /// The last entry, its marks and its access, which the kernel keeps.
        #[state]
        #[derive(Default)]
        pub struct Kept {
            pub last: Option<entries::Entry>,
            pub marks: Vec<entries::Mark>,
            pub access: Option<entries::Access>,
            pub cursor: Cursor,
            pub status: WatchStatus,
        }

        /// Keeps the entries of a shelf.
        #[service]
        pub struct Shelf;

        impl Shelf {
            /// Keep an entry on the shelf `shelf` and return the number of marks.
            pub fn keep(label: String, amount: i64, shelf: u32) -> Result<u32, String> {
                Kept::update(|kept| {
                    kept.last = Some(entries::Entry {
                        label,
                        amount,
                        place: entries::Place::Shelf(shelf),
                    });
                    kept.marks.push(entries::Mark::Fresh);
                    kept.access = Some(entries::Access::READ);
                    kept.cursor.revision += 1;
                    kept.status = WatchStatus::Watching {
                        revision: kept.cursor.revision,
                    };
                })
                .and_then(|()| Kept::read())
                .map(|kept| kept.marks.len() as u32)
                .map_err(|error| error.to_string())
            }

            /// Lend the last entry to `to`, mark it kept and give write access.
            pub fn lend(to: String) -> Result<Option<entries::Entry>, String> {
                Kept::update(|kept| {
                    if let Some(entry) = &mut kept.last {
                        entry.place = entries::Place::Lent(to);
                    }
                    kept.marks.push(entries::Mark::Kept);
                    kept.access = Some(entries::Access::READ | entries::Access::WRITE);
                })
                .and_then(|()| Kept::read())
                .map(|kept| kept.last)
                .map_err(|error| error.to_string())
            }

            /// The last entry that the kernel keeps.
            pub fn last() -> Result<Option<entries::Entry>, String> {
                Kept::read()
                    .map(|kept| kept.last)
                    .map_err(|error| error.to_string())
            }

            /// Return the public status stored in the state.
            pub fn last_status() -> Result<WatchStatus, String> {
                Kept::read()
                    .map(|kept| kept.status)
                    .map_err(|error| error.to_string())
            }

            /// Record a measurement and return its normalized bits.
            pub fn weigh(finite: bool) -> Result<Option<u64>, String> {
                Kept::update(|kept| {
                    if let Some(entry) = &mut kept.last {
                        entry.place = entries::Place::Weighed(if finite { -0.0 } else { f64::NAN });
                    }
                })
                .and_then(|()| Kept::read())
                .map(|kept| match kept.last.map(|entry| entry.place) {
                    Some(entries::Place::Weighed(weight)) => Some(weight.to_bits()),
                    _ => None,
                })
                .map_err(|error| error.to_string())
            }
        }
    }
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::archive;
    use crate::native::{call, hosting, ready};
    use serde_json::json;
    use tembra::WitState;

    /// Natively, the state holds the imported types and the kernel keeps their canonical JSON.
    #[test]
    fn a_state_holds_imported_types_natively() {
        let (mut pool, host) = hosting(archive::orb().unwrap());
        let shelf = ready(&mut pool, &host, "example:archive/shelf@1.0.0");
        assert_eq!(
            call(
                &mut pool,
                &host,
                &shelf,
                "alice",
                "keep",
                json!(["atlas", 3, 7])
            ),
            json!({"tag": "ok", "val": 1})
        );
        assert_eq!(
            call(&mut pool, &host, &shelf, "alice", "lend", json!(["bob"])),
            json!({"tag": "ok", "val": {"label": "atlas", "amount": 3, "place": {"tag": "lent", "val": "bob"}}})
        );
        assert_eq!(
            shelf
                .state::<archive::shelf::Kept>()
                .unwrap()
                .value()
                .unwrap()
                .encode()
                .unwrap(),
            json!({
                "last": {"label": "atlas", "amount": 3, "place": {"tag": "lent", "val": "bob"}},
                "marks": ["fresh", "kept"],
                "access": {"read": true, "write": true},
                "cursor": {"revision": 1},
                "status": {"tag": "watching", "val": {"revision": 1}},
            })
        );
        assert_eq!(
            call(&mut pool, &host, &shelf, "alice", "weigh", json!([false])),
            json!({"tag":"err", "val":"state cannot store NaN or infinite floats"})
        );
        assert_eq!(
            call(&mut pool, &host, &shelf, "alice", "weigh", json!([true])),
            json!({"tag":"ok", "val":0})
        );
        shelf.release().unwrap();
        pool.run_until(host.close()).unwrap();
        assert!(host.errors().is_empty(), "{:?}", host.errors());
    }
}

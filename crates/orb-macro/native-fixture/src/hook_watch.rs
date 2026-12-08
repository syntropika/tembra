//! A fixed-WIT contribution shared by native and compiled hook matrix tests. The contribution
//! runs on no object, so the state and resource accessors of the module's service answer
//! `Outside` in it.
#[tembra::orb(
    package = "example:hook-watch@1.0.0",
    wit = "../runtime-fixture/admission"
)]
pub mod hook_watch {
    use watching::{Lens, Looks};

    /// Raise by one before blocking, through the canonical callback bridge. The raise is 100 when
    /// an accessor of the watcher's state or lens answers anything but `Outside`.
    #[hook("example:admission/guard@1.0.0", priority = 0)]
    pub fn raise(input: guard::Admission) -> guard::Verdict {
        let outside = Looks::read().err() == Some(::tembra::StateError::Outside)
            && Looks::update(|looks| looks.count += 1).err() == Some(::tembra::StateError::Outside)
            && Lens::with(|lens| lens.turns).err() == Some(::tembra::ResourceError::Outside);
        let value = input.value + if outside { 1 } else { 100 };
        guard::Verdict {
            value,
            blocked: value > 10,
        }
    }

    pub mod watching {
        /// How often one watcher looked.
        #[state]
        #[derive(Default)]
        pub struct Looks {
            pub count: u32,
        }

        /// The lens of one watcher, a resource of its object.
        #[resource]
        pub struct Lens {
            pub turns: u32,
        }

        impl Lens {
            #[open]
            pub fn open() -> Self {
                Self { turns: 0 }
            }
        }

        /// Looks through its lens.
        #[service]
        pub struct Watcher;

        impl Watcher {
            /// Turn the lens, count the look and answer how often this watcher looked.
            pub fn look() -> Result<u32, String> {
                Lens::with(|lens| lens.turns += 1).map_err(|error| error.to_string())?;
                Looks::update(|looks| looks.count += 1)
                    .and_then(|()| Looks::read())
                    .map(|looks| looks.count)
                    .map_err(|error| error.to_string())
            }
        }
    }
}

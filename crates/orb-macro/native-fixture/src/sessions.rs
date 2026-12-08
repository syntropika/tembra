//! A native session: its `#[create]` sets the initial state from the inputs, and its task
//! updates the state through the handle. The state's accessors and a resource's `with` answer
//! typed errors outside a call of the owner.
#[tembra::orb(package = "example:session@1.0.0")]
pub mod session {
    use std::cell::RefCell;
    use std::future::Future;
    use std::pin::Pin;
    use std::rc::Rc;

    /// What the host lends each session.
    #[inputs]
    pub struct Inputs {
        /// The progress a new session starts with.
        pub start: u32,
        /// The values the session's task sets, in order, once `gate` is ready.
        pub steps: Vec<u32>,
        /// What the task waits for before its first step, taken by the first session.
        pub gate: RefCell<Option<Pin<Box<dyn Future<Output = ()>>>>>,
        /// The state handle of the last session the create built.
        pub kept: Rc<RefCell<Option<::tembra::State<tracker::Progress>>>>,
        /// What happened, in order, for the host to read back.
        pub seen: Rc<RefCell<Vec<String>>>,
    }

    pub mod tracker {
        use super::Inputs;
        use tembra::Declaration;

        /// The kernel-managed progress of one session.
        #[state]
        #[derive(Default)]
        pub struct Progress {
            pub done: u32,
        }

        impl Progress {
            /// Refuse progress above 100.
            #[validate]
            pub fn bounded(&self) -> Result<(), String> {
                if self.done > 100 {
                    return Err(format!("{} is above 100", self.done));
                }
                Ok(())
            }
        }

        /// A count of each session, a resource of its object.
        #[resource]
        pub struct Tally {
            pub count: u32,
        }

        impl Tally {
            #[open]
            pub fn open() -> Tally {
                Tally { count: 0 }
            }
        }

        /// Tracks the progress of one session.
        #[service]
        pub struct Tracker;

        impl Tracker {
            /// Declare the state from the inputs and a task that sets each step through the
            /// handle. The accessors answer `Outside` here and in the task.
            #[create]
            fn create(inputs: &Inputs, declaration: &Declaration) -> tembra::Result<Self> {
                let seen = inputs.seen.clone();
                seen.borrow_mut().push(format!(
                    "create: read {:?}, with {:?}",
                    Progress::read().err(),
                    Tally::with(|tally| tally.count).err()
                ));
                let state = declaration.state(Progress { done: inputs.start })?;
                *inputs.kept.borrow_mut() = Some(state.clone());
                let steps = inputs.steps.clone();
                let gate = inputs.gate.borrow_mut().take();
                declaration.task(move |scope| {
                    Box::pin(async move {
                        if let Some(gate) = gate {
                            gate.await;
                        }
                        for done in steps {
                            let (state, seen) = (state.clone(), seen.clone());
                            scope
                                .root(move |context| {
                                    Box::pin(async move {
                                        let outside = Progress::read().err();
                                        let answer = match state.update(&context, |progress| {
                                            progress.done = done;
                                        }) {
                                            Ok(progress) => format!("set {}", progress.done),
                                            Err(error) => {
                                                format!("refused {done}: {}", error.reason)
                                            }
                                        };
                                        seen.borrow_mut()
                                            .push(format!("task: read {outside:?}, {answer}"));
                                        Ok(())
                                    })
                                })
                                .await?;
                        }
                        Ok(())
                    })
                })?;
                Ok(Tracker)
            }

            /// The progress, read through the accessor.
            pub fn done() -> Result<u32, String> {
                Progress::read()
                    .map(|progress| progress.done)
                    .map_err(|error| error.to_string())
            }

            /// Add `by` through the accessor and return the progress.
            pub fn add(by: u32) -> Result<u32, String> {
                Progress::update(|progress| progress.done += by)
                    .and_then(|()| Progress::read())
                    .map(|progress| progress.done)
                    .map_err(|error| error.to_string())
            }

            /// Count in the session's tally, and use the tally again inside the closure: the inner
            /// `with` answers its error.
            pub fn nested() -> Result<String, String> {
                Tally::with(|tally| {
                    tally.count += 1;
                    format!("{}: {:?}", tally.count, Tally::with(|_| ()).err())
                })
                .map_err(|error| error.to_string())
            }
        }
    }

    pub mod watcher {
        use super::tracker::{Progress, Tally};

        /// Watches nothing of its own: the accessors of another service's state answer `Outside`.
        #[service]
        pub struct Watcher;

        impl Watcher {
            /// What the progress accessor and the tally's `with` answer in this service.
            pub fn peek() -> String {
                format!(
                    "read {:?}, update {:?}, with {:?}",
                    Progress::read().err(),
                    Progress::update(|progress| progress.done = 1).err(),
                    Tally::with(|tally| tally.count).err()
                )
            }
        }
    }
}

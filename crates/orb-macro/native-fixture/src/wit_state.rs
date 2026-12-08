//! One data-only state shared by native and compiled acceptance tests.
#[tembra::orb(no_std, context, package = "example:wit-state@1.0.0")]
pub mod wit_state {
    pub mod ledger {
        use super::context;
        use alloc::{
            string::{String, ToString},
            vec,
            vec::Vec,
        };
        use core::sync::atomic::{AtomicU32, Ordering};

        /// A test probe independent of the cancelled state candidate.
        static LAST_CANCEL_CALLS: AtomicU32 = AtomicU32::new(0);

        /// A nested record whose numeric text remains text.
        pub struct Entry {
            pub serial: u64,
            pub labels: Vec<String>,
        }

        /// A variant carrying a nested record.
        #[derive(Default)]
        pub enum Phase {
            #[default]
            Idle,
            Selected(Entry),
        }

        /// Exact values without author Serde, Clone or PartialEq implementations.
        #[state(version = 1)]
        pub struct Book {
            pub amount: u64,
            pub debt: i64,
            pub label: String,
            pub items: Vec<Entry>,
            pub samples: Vec<u64>,
            pub bytes: Vec<u8>,
            pub optional: Option<Entry>,
            pub phase: Phase,
            pub ratio: f64,
            pub mutations: u32,
        }

        impl Default for Book {
            fn default() -> Self {
                Self {
                    amount: 9_007_199_254_740_993,
                    debt: -9_007_199_254_740_993,
                    label: String::from("18446744073709551615"),
                    items: vec![entry(1), entry(2), entry(3)],
                    samples: vec![0, 9_007_199_254_740_993, u64::MAX],
                    bytes: vec![0, 127, 255],
                    optional: Some(entry(u64::MAX)),
                    phase: Phase::Idle,
                    ratio: 1.0,
                    mutations: 0,
                }
            }
        }

        impl Book {
            /// Refuse a candidate without adopting any of its fields.
            #[validate]
            pub fn allowed(&self) -> Result<(), String> {
                if self.label == "refused" {
                    return Err(String::from("the label was refused"));
                }
                if self.ratio.is_sign_negative() {
                    return Err(String::from("negative ratio was refused"));
                }
                Ok(())
            }
        }

        /// Construct nested data without needing Clone.
        fn entry(serial: u64) -> Entry {
            Entry {
                serial,
                labels: vec![String::from("9007199254740993")],
            }
        }

        /// Keeps an independent book for every key.
        #[service]
        pub struct Ledger;

        impl Ledger {
            /// Return the current typed snapshot.
            pub fn read() -> Book {
                Book::read().expect("a method of the ledger reads its book")
            }

            /// Store both integer limits and a record-carrying variant.
            pub fn set_bounds() -> Result<Book, String> {
                Book::update(|book| {
                    book.amount = u64::MAX;
                    book.debt = i64::MIN;
                    book.phase = Phase::Selected(entry(u64::MAX));
                    book.mutations += 1;
                })
                .and_then(|()| Book::read())
                .map_err(|error| error.to_string())
            }

            /// Replace one root-list element while keeping the list length.
            pub fn sparse(index: u32, serial: u64) -> Result<Book, String> {
                Book::update(|book| {
                    book.items[index as usize] = entry(serial);
                    book.mutations += 1;
                })
                .and_then(|()| Book::read())
                .map_err(|error| error.to_string())
            }

            /// Grow a root list, which needs a structural replacement.
            pub fn append(serial: u64) -> Result<Book, String> {
                Book::update(|book| {
                    book.items.push(entry(serial));
                    book.mutations += 1;
                })
                .and_then(|()| Book::read())
                .map_err(|error| error.to_string())
            }

            /// Change one numeric-list element while retaining exact wide values.
            pub fn sparse_samples(index: u32, sample: u64) -> Result<Book, String> {
                Book::update(|book| {
                    book.samples[index as usize] = sample;
                    book.mutations += 1;
                })
                .and_then(|()| Book::read())
                .map_err(|error| error.to_string())
            }

            /// Remove a root-list element.
            pub fn remove_first() -> Result<Book, String> {
                Book::update(|book| {
                    book.items.remove(0);
                    book.mutations += 1;
                })
                .and_then(|()| Book::read())
                .map_err(|error| error.to_string())
            }

            /// Explicitly clear an optional field.
            pub fn clear_optional() -> Result<Book, String> {
                Book::update(|book| {
                    book.optional = None;
                    book.mutations += 1;
                })
                .and_then(|()| Book::read())
                .map_err(|error| error.to_string())
            }

            /// Propose a candidate that the author validator refuses.
            pub fn refuse() -> Result<Book, String> {
                Book::update(|book| {
                    book.amount = 0;
                    book.label = String::from("refused");
                })
                .and_then(|()| Book::read())
                .map_err(|error| error.to_string())
            }

            /// Normalize a finite negative zero before it becomes stored state.
            pub fn negative_zero() -> Result<Book, String> {
                Book::update(|book| book.ratio = -0.0)
                    .and_then(|()| Book::read())
                    .map_err(|error| error.to_string())
            }

            /// Preserve a finite integral float outside the exact-integer range.
            pub fn large_finite() -> Result<Book, String> {
                Book::update(|book| book.ratio = 1e20)
                    .and_then(|()| Book::read())
                    .map_err(|error| error.to_string())
            }

            /// Let the author validator refuse a finite negative value.
            pub fn negative_finite() -> Result<Book, String> {
                Book::update(|book| book.ratio = -1.0)
                    .and_then(|()| Book::read())
                    .map_err(|error| error.to_string())
            }

            /// Propose a nonfinite candidate, which the typed boundary refuses.
            pub fn nonfinite() -> Result<Book, String> {
                Book::update(|book| book.ratio = f64::INFINITY)
                    .and_then(|()| Book::read())
                    .map_err(|error| error.to_string())
            }

            /// Preserve the kernel category of a rejected value and of an author-rule refusal.
            pub fn update_error(nonfinite: bool) -> Option<(String, String)> {
                Book::update(|book| {
                    book.ratio = if nonfinite { f64::INFINITY } else { -1.0 };
                })
                .err()
                .map(|error| (String::from(error.code()), String::from(error.reason())))
            }

            /// Retain the inner commit when an outer candidate becomes stale.
            pub fn nested() -> Result<(u32, Book), String> {
                let mut calls = 0;
                let retained = Book::update(|book| {
                    calls += 1;
                    let _ = Book::update(|inner| {
                        inner.amount = u64::MAX;
                        inner.mutations += 1;
                    });
                    book.amount = 0;
                })
                .and_then(|()| Book::read())
                .map_err(|error| error.to_string())?;
                Ok((calls, retained))
            }

            /// Preserve the inner commit while reporting the outer author's refusal.
            pub fn nested_refused() -> Result<Book, String> {
                Book::update(|book| {
                    let _ = Book::update(|inner| {
                        inner.amount = u64::MAX;
                        inner.mutations += 1;
                    });
                    book.label = String::from("refused");
                })
                .and_then(|()| Book::read())
                .map_err(|error| error.to_string())
            }

            /// Cancel during the change. Cancellation takes precedence over the invalid candidate.
            pub fn cancel_refused() -> Result<Book, String> {
                LAST_CANCEL_CALLS.store(0, Ordering::Relaxed);
                Book::update(|book| {
                    context::cancel().expect("an admitted callback has context");
                    LAST_CANCEL_CALLS.fetch_add(1, Ordering::Relaxed);
                    book.label = String::from("refused");
                })
                .and_then(|()| Book::read())
                .map_err(|error| error.to_string())
            }

            /// Ask to mutate after cancelling the call. The kernel refuses before the closure runs.
            pub fn cancel() -> Result<(u32, Book), String> {
                LAST_CANCEL_CALLS.store(0, Ordering::Relaxed);
                context::cancel().expect("an admitted callback has context");
                let mut calls = 0;
                let retained = Book::update(|book| {
                    calls += 1;
                    LAST_CANCEL_CALLS.fetch_add(1, Ordering::Relaxed);
                    book.amount = 0;
                })
                .and_then(|()| Book::read())
                .map_err(|error| error.to_string())?;
                Ok((calls, retained))
            }

            /// Read the closure count after a caller has observed cancellation.
            pub fn cancel_calls() -> u32 {
                LAST_CANCEL_CALLS.load(Ordering::Relaxed)
            }
        }
    }
}

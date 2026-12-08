//! One Orb that builds natively and as a component, so that a test compares the two:
//! `executor-wasm/tests/orb_macro_parity.rs` installs `parity::orb(..)` in one host and the
//! component `just test-orb-parity` builds from this crate in another, makes the same calls on both
//! and requires the same answers, as the macro promises that a module behaves alike either way.
//!
//! Each module of the Orb serves one feature of that test's list. `imports` turns the dials of
//! another Orb, through the plain import and the view of the import by key; `cancellation` stops
//! awaiting a call of the plain import; `ledger` keeps a state, and `sketching` one holding an
//! internally tagged enum; `tallies` issues WIT resources, and `vault`, a private service's module,
//! a WIT resource and a state each in a module below it; `checks` takes and returns what the
//! boundary checks; `names` names the types of `checks` through a `use` with `as` and an alias;
//! `cellar` holds root resources, one depending on the other; and `dock` gives each object of a
//! service resources of its own, one depending on a root resource and one on the other, and each
//! raft a buoy whose `#[open]` fails once the root's one buoy is taken; `custody` answers the
//! typed errors of the state and resource accessors outside their owner, in a cancelled call, in a
//! reentrant `with` and for a default the rule refuses. A new scenario is a module here, or a
//! function of one, and a row of the test's list. The Orb holds nothing a native host refuses by
//! design, a hook declaration, a synchronous import or a WASI import, and nothing native only: a
//! `#[create]` and a task, which set and update a state through its handle, are native only, and
//! `native-fixture/tests/session.rs` covers them.

#[tembra::orb(
    package = "example:parity@1.0.0",
    context,
    wit = "consumed",
    import = "example:dials/dial@1.0.0",
    import("example:dials/dial@1.0.0", keyed)
)]
pub mod parity {
    /// Turns the dials of another Orb: its `main` dial through the plain import, which the Orb's
    /// root holds, and the dial of a key through the view of the import by key, which a call
    /// acquires and drops.
    pub mod imports {
        use super::{dial, dial_ref};

        #[service]
        pub struct Dialing;

        impl Dialing {
            /// Turn the provider's `main` dial by each amount and return where it stands then.
            pub async fn turn_main(amounts: Vec<u32>) -> u64 {
                for amount in amounts {
                    dial::turn(amount)
                        .await
                        .expect("an admitted method can import");
                }
                dial::position()
                    .await
                    .expect("an admitted method can import")
            }

            /// Turn the dial of `key` by `by` through a view, which the call drops as it ends, and
            /// return where the dial stands then, or why the provider refused the key.
            pub async fn turn_at(key: String, by: u32) -> Result<u64, String> {
                let dial = dial_ref::get(vec![key])
                    .await
                    .map_err(|error| error.to_string())??;
                dial.turn(by).await.map_err(|error| error.to_string())?;
                dial.position().await.map_err(|error| error.to_string())
            }

            /// Turn the dial of `key` by `by` through two views and the dial of `other` through a
            /// third, and return what each turn answered and where both dials stand then.
            pub async fn turn_both(
                key: String,
                other: String,
                by: u32,
            ) -> Result<Vec<u64>, String> {
                let first = dial_ref::get(vec![key.clone()])
                    .await
                    .map_err(|error| error.to_string())??;
                let again = dial_ref::get(vec![key])
                    .await
                    .map_err(|error| error.to_string())??;
                let second = dial_ref::get(vec![other])
                    .await
                    .map_err(|error| error.to_string())??;
                Ok(vec![
                    first.turn(by).await.map_err(|error| error.to_string())?,
                    again.turn(by).await.map_err(|error| error.to_string())?,
                    second.turn(by).await.map_err(|error| error.to_string())?,
                    first.position().await.map_err(|error| error.to_string())?,
                    second.position().await.map_err(|error| error.to_string())?,
                ])
            }
        }
    }

    /// Calls the plain import's `hold`, which answers once its call is cancelled: a method that
    /// stops awaiting the call cancels it and ends once it has ended, and a method its caller
    /// cancels cancels the call it awaits.
    pub mod cancellation {
        use super::dial;

        #[service]
        pub struct Glancing;

        impl Glancing {
            /// Where the provider's `main` dial stands if `hold` answers at once, and 0 otherwise:
            /// the method stops awaiting the call after one poll.
            pub async fn glance() -> u64 {
                let mut held = core::pin::pin!(dial::hold());
                core::future::poll_fn(|cx| {
                    core::task::Poll::Ready(match core::future::Future::poll(held.as_mut(), cx) {
                        core::task::Poll::Ready(position) => {
                            position.expect("an admitted method can import")
                        }
                        core::task::Poll::Pending => 0,
                    })
                })
                .await
            }

            /// Where the provider's `main` dial stands, once `hold` answers.
            pub async fn wait() -> u64 {
                dial::hold().await.expect("an admitted method can import")
            }
        }
    }

    pub mod construction {
        use super::{context, dial};

        /// Readings from the object's initializer and its subsequent callback.
        #[state]
        pub struct Readings {
            pub initial: String,
            pub sample: u64,
        }

        impl Default for Readings {
            /// Read the context and provider during component state initialization.
            fn default() -> Self {
                #[cfg(target_arch = "wasm32")]
                {
                    if let Ok(initial) = context::principal()
                        && context::log(context::Level::Info, "created").is_ok()
                    {
                        // This WIT function is synchronous, so its shared Rust wrapper is ready
                        // on the first poll even when the host awaits the provider internally.
                        let mut sample = core::pin::pin!(dial::sample());
                        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
                        if let core::task::Poll::Ready(Ok(sample)) =
                            core::future::Future::poll(sample.as_mut(), &mut cx)
                        {
                            return Self { initial, sample };
                        }
                    }
                }
                Self {
                    initial: String::new(),
                    sample: 0,
                }
            }
        }

        #[service]
        pub struct Readout;

        impl Readout {
            /// The principal and sample read when the object was created.
            pub fn initial() -> Result<(String, u64), String> {
                let readings = Readings::read().map_err(|error| error.to_string())?;
                Ok((readings.initial, readings.sample))
            }

            /// Read the context and provider from a component's admitted callback.
            pub async fn check() -> Result<(String, u64), String> {
                let principal = context::principal().map_err(|error| error.to_string())?;
                context::log(context::Level::Info, "checked").map_err(|error| error.to_string())?;
                let sample = dial::sample().await.map_err(|error| error.to_string())?;
                Ok((principal, sample))
            }
        }
    }

    /// Keeps a WIT state record with entries, an optional variant, a 64-bit balance and flags
    /// stored as a record of booleans.
    pub mod ledger {
        /// One deposit.
        #[derive(serde::Serialize, serde::Deserialize)]
        pub struct Entry {
            pub label: String,
            pub amount: u64,
        }

        /// What moved the balance last.
        #[derive(serde::Serialize, serde::Deserialize)]
        pub enum Movement {
            Opened,
            Deposit(u64),
            Transfer { to: String, amount: u64 },
        }

        /// What the book went through. The state's `Default` starts it from its own.
        #[derive(Default, serde::Serialize, serde::Deserialize)]
        pub struct Marks {
            pub audited: bool,
            pub disputed: bool,
        }

        /// The book of one ledger object, which the kernel keeps.
        #[state]
        #[derive(Default, serde::Serialize, serde::Deserialize)]
        pub struct Book {
            pub entries: Vec<Entry>,
            pub last: Option<Movement>,
            pub balance: i64,
            pub marks: Marks,
        }

        #[service]
        pub struct Ledger;

        impl Ledger {
            /// Open the book anew: no entry, a zero balance and no mark.
            pub fn open() -> Book {
                Book::update(|book| {
                    *book = Book {
                        entries: Vec::new(),
                        last: Some(Movement::Opened),
                        balance: 0,
                        marks: Marks::default(),
                    };
                })
                .expect("a call of the owner updates it");
                Book::read().expect("a call of the owner reads it")
            }

            /// Record a deposit and return the balance after it.
            pub fn deposit(label: String, amount: u64) -> i64 {
                Book::update(|book| {
                    book.balance += amount as i64;
                    book.entries.push(Entry { label, amount });
                    book.last = Some(Movement::Deposit(amount));
                })
                .expect("a call of the owner updates it");
                Book::read().expect("a call of the owner reads it").balance
            }

            /// Move `amount` to `to` and return the balance after it, or why the balance is short.
            pub fn transfer(to: String, amount: u64) -> Result<i64, String> {
                if Book::read().map_err(|error| error.to_string())?.balance < amount as i64 {
                    return Err(format!("the balance is short of {amount}"));
                }
                Ok(Book::update(|book| {
                    book.balance -= amount as i64;
                    book.last = Some(Movement::Transfer { to, amount });
                })
                .and_then(|()| Book::read())
                .map_err(|error| error.to_string())?
                .balance)
            }

            /// Set the marks and return the ones set before.
            pub fn mark(marks: Marks) -> Marks {
                let before = Book::read().expect("a call of the owner reads it").marks;
                Book::update(|book| book.marks = marks).expect("a call of the owner updates it");
                before
            }

            /// The book as the kernel keeps it.
            pub fn kept() -> Book {
                Book::read().expect("a call of the owner reads it")
            }
        }
    }

    /// Keeps a sketch in WIT state independently of the shape its Serde tag specifies.
    pub mod sketching {
        /// The shape drawn. Serde uses a `kind` tag and WIT uses a variant.
        #[derive(Default, serde::Serialize, serde::Deserialize)]
        #[serde(tag = "kind")]
        pub enum Shape {
            #[default]
            Dot,
            Circle {
                radius: u32,
            },
            Square {
                side: u32,
            },
        }

        /// The sketch of one sketching object, which the kernel keeps.
        #[state]
        #[derive(Default, serde::Serialize, serde::Deserialize)]
        pub struct Sketch {
            pub shape: Shape,
            pub strokes: u32,
        }

        #[service]
        pub struct Sketching;

        impl Sketching {
            /// Draw a circle of `radius` and return the radius the state reads back.
            pub fn circle(radius: u32) -> u32 {
                Sketch::update(|sketch| {
                    sketch.shape = Shape::Circle { radius };
                    sketch.strokes += 1;
                })
                .expect("a call of the owner updates it");
                match Sketch::read().expect("a call of the owner reads it").shape {
                    Shape::Circle { radius } => radius,
                    Shape::Dot | Shape::Square { .. } => 0,
                }
            }

            /// Draw a square of `side` and return the side the state reads back.
            pub fn square(side: u32) -> u32 {
                Sketch::update(|sketch| {
                    sketch.shape = Shape::Square { side };
                    sketch.strokes += 1;
                })
                .expect("a call of the owner updates it");
                match Sketch::read().expect("a call of the owner reads it").shape {
                    Shape::Square { side } => side,
                    Shape::Dot | Shape::Circle { .. } => 0,
                }
            }
        }
    }

    /// A service in a private module, whose state sits in a module below it, `kept`, and whose WIT
    /// resource, with a constructor that counts in that state, in another, `tags`: each belongs to
    /// the service of the nearest service's module above it.
    mod vault {
        pub mod kept {
            /// How many tokens an object of the vault issued.
            #[state]
            #[derive(Default, serde::Serialize, serde::Deserialize)]
            pub struct Issued {
                pub count: u32,
            }
        }

        pub mod tags {
            /// A numbered token.
            #[wit_resource]
            pub struct Token {
                n: u32,
            }

            impl Token {
                /// A token numbered `n`, counted in the state of the object issuing it.
                #[constructor]
                pub fn new(n: u32) -> Token {
                    super::kept::Issued::update(|issued| issued.count += 1)
                        .expect("a call of the owner updates it");
                    Token { n }
                }

                /// The token's number.
                pub fn number(&self) -> u32 {
                    self.n
                }
            }
        }

        #[service]
        pub struct Vault;

        impl Vault {
            /// A token numbered `n`.
            pub fn open(n: u32) -> tags::Token {
                tags::Token::new(n)
            }

            /// How many tokens this object issued.
            pub fn issued() -> u32 {
                kept::Issued::read()
                    .expect("a call of the owner reads it")
                    .count
            }
        }
    }

    /// Issues WIT resources, which its callers own: a caller constructs a tally or receives some,
    /// alone or nested, calls their methods through the handles and drops them, which drops the
    /// tallies.
    pub mod tallies {
        use std::cell::Cell;

        std::thread_local! {
            /// How many tallies were dropped on this thread: a test's host runs on its own.
            static DROPPED: Cell<u32> = const { Cell::new(0) };
        }

        /// A running total its caller owns.
        #[wit_resource]
        pub struct Tally {
            total: Cell<u32>,
        }

        impl Tally {
            /// A tally starting at `start`: the resource's constructor.
            #[constructor]
            pub fn new(start: u32) -> Tally {
                Tally {
                    total: Cell::new(start),
                }
            }

            /// Add to the total and return it.
            pub fn add(&self, by: u32) -> u32 {
                self.total.set(self.total.get() + by);
                self.total.get()
            }

            /// The total: an async method.
            pub async fn total(&self) -> u32 {
                self.total.get()
            }

            /// A tally starting at the sum of the starts: a static function of the resource.
            pub fn summed(starts: Vec<u32>) -> Tally {
                Tally::new(starts.into_iter().sum())
            }
        }

        impl Drop for Tally {
            fn drop(&mut self) {
                DROPPED.with(|dropped| dropped.set(dropped.get() + 1));
            }
        }

        #[service]
        pub struct Tallies;

        impl Tallies {
            /// A tally starting at `start`.
            pub fn start(start: u32) -> Tally {
                Tally::new(start)
            }

            /// A tally for each start, in a list, and one at their sum in an option when there is
            /// more than one: owned results nested in a tuple.
            pub fn several(starts: Vec<u32>) -> (Vec<Tally>, Option<Tally>) {
                let sum = (starts.len() > 1).then(|| Tally::summed(starts.clone()));
                (starts.into_iter().map(Tally::new).collect(), sum)
            }

            /// A tally at an even start, or why not: an owned result in a `Result`.
            pub fn even(start: u32) -> Result<Tally, String> {
                if start.is_multiple_of(2) {
                    Ok(Tally::new(start))
                } else {
                    Err(format!("{start} is odd"))
                }
            }

            /// How many tallies were dropped.
            pub fn dropped() -> u32 {
                DROPPED.with(Cell::get)
            }
        }
    }

    /// Takes and returns what the boundary checks: arguments that do not read as the parameters
    /// fail a call before its method runs, and a result the boundary cannot carry fails it after.
    pub mod checks {
        /// A point of a grid.
        pub struct Point {
            pub x: i32,
            pub y: i32,
        }

        /// A colour.
        #[derive(Debug)]
        pub enum Colour {
            Red,
            Green,
        }

        /// A shape, with a size or none.
        pub enum Shape {
            Dot,
            Square(u32),
        }

        /// Switches.
        pub struct Switches {
            pub on: bool,
            pub loud: bool,
        }

        #[service]
        pub struct Checks;

        impl Checks {
            /// The sum of two bytes.
            pub fn add(a: u8, b: u8) -> u16 {
                u16::from(a) + u16::from(b)
            }

            /// The quotient, which the boundary carries only when finite.
            pub fn ratio(dividend: f32, divisor: f32) -> f32 {
                dividend / divisor
            }

            /// The code point of a character.
            pub fn code(character: char) -> u32 {
                u32::from(character)
            }

            /// The point moved by `by` along each axis.
            pub fn shift(point: Point, by: i32) -> Point {
                Point {
                    x: point.x + by,
                    y: point.y + by,
                }
            }

            /// The name of the colour.
            pub fn named(colour: Colour) -> String {
                format!("{colour:?}")
            }

            /// The area of the shape.
            pub fn area(shape: Shape) -> u64 {
                match shape {
                    Shape::Dot => 0,
                    Shape::Square(side) => u64::from(side) * u64::from(side),
                }
            }

            /// The switches, each turned the other way.
            pub fn flipped(switches: Switches) -> Switches {
                Switches {
                    on: !switches.on,
                    loud: !switches.loud,
                }
            }

            /// The value, or 0 without one.
            pub fn or_zero(value: Option<u64>) -> u64 {
                value.unwrap_or(0)
            }

            /// Half of an even value, or why not.
            pub fn halve(value: u32) -> Result<u32, String> {
                if value.is_multiple_of(2) {
                    Ok(value / 2)
                } else {
                    Err(format!("{value} is odd"))
                }
            }
        }
    }

    /// Names the types of `checks` as rustc resolves them: through a `use` that renames the type
    /// and through an alias that is only a path, which the WIT spells `point` and `colour`.
    pub mod names {
        use super::checks::Point as Spot;

        /// The colour of `checks`, under another name.
        pub type Hue = super::checks::Colour;

        #[service]
        pub struct Names;

        impl Names {
            /// The point mirrored through the origin.
            pub fn mirrored(spot: Spot) -> Spot {
                Spot {
                    x: -spot.x,
                    y: -spot.y,
                }
            }

            /// Whether the colour is red.
            pub fn red(hue: Hue) -> bool {
                matches!(hue, Hue::Red)
            }
        }
    }

    /// Two resources of the Orb's root, the cache depending on the database, whose rows its
    /// `#[open]` function reads: the cache comes first here, and opens after the database.
    pub mod cellar {
        use core::cell::Cell;

        /// The rows the database held when the cache opened.
        #[resource(depends = [Db])]
        pub struct Cache {
            pub seen: u32,
        }

        impl Cache {
            #[open]
            pub fn open() -> Cache {
                Cache {
                    seen: Db::with(|db| db.rows.get()).expect("a call of the owner uses it"),
                }
            }
        }

        /// The database, and its rows.
        #[resource]
        pub struct Db {
            pub rows: Cell<u32>,
        }

        impl Db {
            #[open]
            pub fn open() -> Db {
                Db { rows: Cell::new(3) }
            }
        }

        pub mod stock {
            use super::{Cache, Db};

            #[service]
            pub struct Stock;

            impl Stock {
                /// Add rows to the database: the rows the cache saw when it opened, and the
                /// database's rows now.
                pub fn add(rows: u32) -> (u32, u32) {
                    let now = Db::with(|db| {
                        db.rows.set(db.rows.get() + rows);
                        db.rows.get()
                    })
                    .expect("a call of the owner uses it");
                    (
                        Cache::with(|cache| cache.seen).expect("a call of the owner uses it"),
                        now,
                    )
                }
            }
        }
    }

    /// A resource of the root, the harbor, and two of each `Ship` object: its mooring, whose
    /// `#[open]` function takes the harbor's next berth, and its line, whose `#[open]` function
    /// reads the mooring's berth and whose value each call changes.
    pub mod dock {
        use core::cell::Cell;

        /// The berths issued so far.
        #[resource]
        pub struct Harbor {
            pub issued: Cell<u32>,
        }

        impl Harbor {
            #[open]
            pub fn open() -> Harbor {
                Harbor {
                    issued: Cell::new(0),
                }
            }
        }

        pub mod ship {
            use super::Harbor;

            #[service]
            pub struct Ship;

            impl Ship {
                /// The berth this ship moors at.
                pub fn berth() -> u32 {
                    Mooring::with(|mooring| mooring.berth).expect("a call of the owner uses it")
                }

                /// Tie `knots` more in this ship's line, and answer how many it has.
                pub fn tie(knots: u32) -> u32 {
                    Line::with(|line| {
                        line.knots += knots;
                        line.knots
                    })
                    .expect("a call of the owner uses it")
                }
            }

            /// The berth of one ship, the next the harbor issues.
            #[resource(depends = [Harbor])]
            pub struct Mooring {
                pub berth: u32,
            }

            impl Mooring {
                #[open]
                pub fn open() -> Mooring {
                    let berth = Harbor::with(|harbor| {
                        harbor.issued.set(harbor.issued.get() + 1);
                        harbor.issued.get()
                    })
                    .expect("a call of the owner uses it");
                    Mooring { berth }
                }
            }

            /// The line of one ship, tied at its berth.
            #[resource(depends = [Mooring])]
            pub struct Line {
                pub berth: u32,
                pub knots: u32,
            }

            impl Line {
                #[open]
                pub fn open() -> Line {
                    Line {
                        berth: Mooring::with(|mooring| mooring.berth)
                            .expect("a call of the owner uses it"),
                        knots: 0,
                    }
                }
            }
        }

        /// The one buoy of the root, which the first raft takes.
        #[resource]
        pub struct Buoys {
            pub free: Cell<u32>,
        }

        impl Buoys {
            #[open]
            pub fn open() -> Buoys {
                Buoys { free: Cell::new(1) }
            }
        }

        pub mod raft {
            use super::Buoys;

            #[service]
            pub struct Raft;

            impl Raft {
                /// The buoy this raft is tied to.
                pub fn buoy() -> u32 {
                    Buoy::with(|buoy| buoy.number).expect("a call of the owner uses it")
                }
            }

            /// The buoy of one raft, which the root's buoys hand out while one is free: the open
            /// of every raft after the first answers `Err`, which fails the raft's creation.
            #[resource(depends = [Buoys])]
            pub struct Buoy {
                pub number: u32,
            }

            impl Buoy {
                #[open]
                pub fn open() -> Result<Buoy, String> {
                    Buoys::with(|buoys| match buoys.free.get() {
                        0 => Err(String::from("no buoy is free")),
                        free => {
                            buoys.free.set(free - 1);
                            Ok(Buoy { number: free })
                        }
                    })
                    .map_err(|error| error.to_string())?
                }
            }
        }
    }

    pub mod progress {
        /// Match the native session's initial value and validation rule in the component.
        #[state]
        pub struct Progress {
            pub done: u32,
        }

        impl Default for Progress {
            fn default() -> Self {
                Self { done: 7 }
            }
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

        #[service]
        pub struct Tracker;

        impl Tracker {
            /// Set the same candidate a native session task would submit.
            pub fn set(done: u32) -> Result<u32, String> {
                Progress::update(|progress| progress.done = done)
                    .and_then(|()| Progress::read())
                    .map(|progress| progress.done)
                    .map_err(|error| error.to_string())
            }
        }
    }

    /// The typed errors of the accessors: a holder's count, which another service's method reads
    /// and updates outside its owner, which a cancelled call cannot change, and which
    /// `#[validate]` bounds; a holder's seal, which a `with` inside its own `with` finds busy; and
    /// a strict count, whose default the rule refuses, so no object of its service is created.
    pub mod custody {
        pub mod holder {
            use core::cell::Cell;

            /// The count of one holder, at most 10.
            #[state]
            #[derive(Default)]
            pub struct Count {
                pub value: u32,
            }

            impl Count {
                /// Refuse a count above 10.
                #[validate]
                pub fn small(&self) -> Result<(), String> {
                    if self.value > 10 {
                        return Err(format!("{} is above 10", self.value));
                    }
                    Ok(())
                }
            }

            /// The seal of one holder, and how often it was used.
            #[resource]
            pub struct Seal {
                pub uses: Cell<u32>,
            }

            impl Seal {
                #[open]
                pub fn open() -> Seal {
                    Seal { uses: Cell::new(0) }
                }
            }

            #[service]
            pub struct Holder;

            impl Holder {
                /// Add `by` to the count, or answer why the count was kept.
                pub fn add(by: u32) -> Result<u32, String> {
                    Count::update(|count| count.value += by)
                        .and_then(|()| Count::read())
                        .map(|count| count.value)
                        .map_err(|error| format!("{error:?}"))
                }

                /// Add `by` to the count once the provider's `hold` answers, which it does once
                /// the call is cancelled: the update answers `Cancelled` and keeps the count.
                pub async fn patient(by: u32) -> Result<u32, String> {
                    super::super::dial::hold()
                        .await
                        .expect("an admitted method can import");
                    Count::update(|count| count.value += by)
                        .and_then(|()| Count::read())
                        .map(|count| count.value)
                        .map_err(|error| format!("{error:?}"))
                }

                /// Use the seal, and use it again inside that use: the inner `with` answers its
                /// error, and the outer one the uses so far.
                pub fn nested() -> String {
                    let answer = Seal::with(|seal| {
                        seal.uses.set(seal.uses.get() + 1);
                        format!("{}: {:?}", seal.uses.get(), Seal::with(|_| ()).err())
                    });
                    format!("{answer:?}")
                }
            }
        }

        pub mod onlooker {
            use super::holder::{Count, Seal};

            #[service]
            pub struct Onlooker;

            impl Onlooker {
                /// What the holder's count accessors and seal answer in this service.
                pub fn peek() -> String {
                    format!(
                        "read {:?}, update {:?}, with {:?}",
                        Count::read().err(),
                        Count::update(|count| count.value = 1).err(),
                        Seal::with(|seal| seal.uses.get()).err()
                    )
                }
            }
        }

        pub mod strict {

            /// A count whose default, 99, the rule refuses.
            #[state]
            pub struct Strict {
                pub value: u32,
            }

            impl Default for Strict {
                fn default() -> Self {
                    Strict { value: 99 }
                }
            }

            impl Strict {
                /// Refuse a count above 10.
                #[validate]
                pub fn small(&self) -> Result<(), String> {
                    if self.value > 10 {
                        return Err(format!("{} is above 10", self.value));
                    }
                    Ok(())
                }
            }

            #[service]
            pub struct Strictly;

            impl Strictly {
                /// The count, which no call reads: the object is never created.
                pub fn value() -> Result<u32, String> {
                    Strict::read()
                        .map(|strict| strict.value)
                        .map_err(|error| format!("{error:?}"))
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[tembra::orb(
    package = "example:construction@1.0.0",
    context,
    wit = "consumed",
    import = "example:dials/dial@1.0.0"
)]
pub mod construction_native {
    pub use ::tembra::ContextError;
    use std::{cell::RefCell, future::Future, pin::Pin};

    /// Let the parity test observe the object before its task runs.
    #[inputs]
    pub struct Gate {
        pub wait: RefCell<Option<Pin<Box<dyn Future<Output = ()>>>>>,
    }

    pub mod construction {
        use super::{Gate, context, dial};

        /// Readings from the object's create and its subsequent task.
        #[state]
        #[derive(Default)]
        pub struct Readings {
            pub initial: String,
            pub sample: u64,
        }

        #[service]
        pub struct Readout;

        impl Readout {
            /// Initialize from the provider, then declare a task that uses the same authority.
            #[create]
            async fn create(
                inputs: &Gate,
                declaration: &::tembra::Declaration,
            ) -> ::tembra::Result<Self> {
                let initial = context::principal()?;
                context::log(context::Level::Info, "created")?;
                let sample = dial::sample().await?;
                let state = declaration.state(Readings { initial, sample })?;
                let wait = inputs.wait.borrow_mut().take();
                declaration.task(move |task| {
                    Box::pin(async move {
                        if let Some(wait) = wait {
                            wait.await;
                        }
                        task.root(move |context| {
                            let principal = super::context::principal();
                            Box::pin(async move {
                                let principal = principal?;
                                super::context::log(super::context::Level::Info, "checked")?;
                                let sample = dial::sample().await?;
                                state.update(&context, |value| {
                                    value.initial = principal;
                                    value.sample = sample;
                                })?;
                                Ok(())
                            })
                        })
                        .await
                    })
                })?;
                Ok(Self)
            }

            /// Read the values published by create or by the task.
            pub fn initial() -> Result<(String, u64), String> {
                let readings = Readings::read().map_err(|error| error.to_string())?;
                Ok((readings.initial, readings.sample))
            }
        }
    }
}

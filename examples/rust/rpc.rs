//! Expose native Rust methods over application-owned, newline-framed JSON bytes.

use futures::{
    FutureExt, SinkExt, StreamExt,
    channel::{mpsc, oneshot},
    executor::{LocalPool, block_on},
};
use serde_json::Value;
use std::{
    cell::Cell,
    io::{self, BufRead, Read, Write},
    rc::Rc,
    sync::{Arc, Mutex, mpsc as output_queue},
    task::{Poll, Waker},
};
use tembra::{
    Context, Declaration, Error, Host, Orb, Result, Service, State, StateContract, WitState,
    contracts::Contract, rpc,
};

const COUNTER: &str = "example.counter";
const TYPED_COUNTER: &str = "rpc-example::example:rpc/counter@1.0.0";
const COUNTER_CONTRACT: &str = "example:rpc/counter@1.0.0";
const PRINCIPAL: &str = "trusted-client";
const MAX_FRAME: usize = 65_536;
const QUEUE_CAPACITY: usize = 8;
const MAX_OUTPUT_BYTES: usize = 4 * MAX_FRAME;
const METHODS: [&str; 7] = [
    "set",
    "read",
    "echo",
    "principal",
    "wait",
    "cancelled",
    "oversize",
];

/// The WIT state record `counter` of `example:rpc/state-counter`. Serde writes its canonical form:
/// exact integers and the WIT field names in lower camel case.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Counter {
    count: i32,
    started: bool,
    blob: String,
    owner_id: u64,
}

impl WitState for Counter {
    fn encode(&self) -> Result<Value> {
        serde_json::to_value(self).map_err(|error| Error::invalid("state", error.to_string()))
    }

    fn decode(value: Value) -> Result<Self> {
        serde_json::from_value(value).map_err(|error| Error::invalid("state", error.to_string()))
    }

    fn duplicate(&self) -> Self {
        self.clone()
    }

    fn normalize(&mut self, _: &StateContract) -> Result<()> {
        Ok(())
    }

    fn validate(&self, _: &StateContract) -> Result<()> {
        Ok(())
    }
}

struct TaskCounter {
    state: State<Counter>,
    updates: mpsc::Sender<(i32, oneshot::Sender<Result<i32>>)>,
}

/// Seed the state from the object's key and run its update queue under the object's authority.
fn create_task_counter(declaration: Declaration) -> Result<TaskCounter> {
    let count = declaration
        .address()?
        .key
        .first()
        .and_then(|part| part.parse().ok())
        .unwrap_or_default();
    let state = declaration.state(Counter {
        count,
        started: false,
        blob: String::new(),
        owner_id: u64::MAX,
    })?;
    let (updates, mut pending) = mpsc::channel::<(i32, oneshot::Sender<Result<i32>>)>(0);
    let handle = state.clone();
    declaration.task(move |scope| {
        async move {
            let signal = scope.signal();
            let cancelled = signal.cancelled().fuse();
            futures::pin_mut!(cancelled);
            loop {
                let (count, reply) = futures::select! {
                    update = pending.next().fuse() => match update {
                        Some(update) => update,
                        None => return Ok(()),
                    },
                    () = cancelled => return Ok(()),
                };
                let state = handle.clone();
                let result = scope
                    .root(move |context| {
                        async move { Ok(state.update(&context, |next| next.count = count)?.count) }
                            .boxed_local()
                    })
                    .await;
                let _ = reply.send(result);
            }
        }
        .boxed_local()
    })?;
    Ok(TaskCounter { state, updates })
}

/// Queue a change and return the value adopted by the task.
async fn task_set(counter: Rc<TaskCounter>, _: Context, (count,): (i32,)) -> Result<i32> {
    let (reply, result) = oneshot::channel();
    counter
        .updates
        .clone()
        .send((count, reply))
        .await
        .map_err(|error| Error::invalid("task", error.to_string()))?;
    result
        .await
        .map_err(|error| Error::invalid("task", error.to_string()))?
}

/// Update the WIT state record under the admitted call.
async fn set(state: Rc<State<Counter>>, context: Context, (count,): (i32,)) -> Result<i32> {
    state.update(&context, |next| next.count = count)?;
    Ok(count)
}

/// Return the count of the state record.
async fn read(state: Rc<State<Counter>>, _: Context, _: Value) -> Result<i64> {
    Ok(state.read()?.count.into())
}

/// Declare the methods and state served by this example's connection.
fn counter() -> Orb {
    let cancellations = Rc::new(Cell::new(0_u32));
    let waiting = cancellations.clone();
    let contract = Contract::from_source(
        "rpc-state.wit",
        include_str!("../../crates/tembra/tests/support/rpc-state.wit"),
        None,
    )
    .expect("valid example WIT");
    let schema = StateContract::from_prepared(contract.prepared().clone(), COUNTER_CONTRACT)
        .expect("checked state role");
    let signature = contract
        .service_signatures()
        .expect("valid service signatures")
        .remove(COUNTER_CONTRACT);
    let create = |declaration: Declaration| {
        declaration.state(Counter {
            count: 0,
            started: false,
            blob: String::new(),
            owner_id: u64::MAX,
        })
    };
    let typed = Service::new(TYPED_COUNTER, create_task_counter)
        .state::<Counter>(schema.clone())
        .signature(signature)
        .contract(COUNTER_CONTRACT, &contract.prepared().encode())
        .method("set", task_set)
        .method("read", |counter, _, _: [Value; 0]| async move {
            Ok(counter.state.read()?.count)
        });
    let service = Service::new(COUNTER, create)
        .state::<Counter>(schema)
        .method("set", set)
        .method("read", read)
        .method("echo", |_, _, (value,): (Value,)| async move { Ok(value) })
        .method("principal", |_, context, _: ()| async move {
            context.principal()
        })
        .method("wait", move |state, context, _: ()| {
            let cancellations = waiting.clone();
            async move {
                let signal = context.signal();
                state.update(&context, |next| next.started = true)?;
                signal.cancelled().await;
                cancellations.set(cancellations.get() + 1);
                // Cancellation does not permit another state write with the expired context.
                signal.check()?;
                Ok(())
            }
        })
        .method("cancelled", move |_, _, _: ()| {
            let cancellations = cancellations.clone();
            async move { Ok(cancellations.get()) }
        })
        .method("oversize", |state, context, _: ()| async move {
            state.update(&context, |next| next.blob = "x".repeat(MAX_FRAME))?;
            Ok(())
        })
        .method("hidden", |_, _, _: ()| async move { Ok("private") });
    let service = service.access(|principal| {
        if principal == PRINCIPAL {
            METHODS.into_iter().map(str::to_owned).collect()
        } else {
            Default::default()
        }
    });
    Orb::new("rpc-example", 1).service(service).service(typed)
}

/// Report transport failures through the same typed error boundary as native RPC.
fn io_error(error: io::Error) -> Error {
    Error::invalid("stdio", error.to_string())
}

#[derive(Default)]
struct WriteBudget {
    ordinary_frames: usize,
    ordinary_bytes: usize,
    control_frames: usize,
    waiting: Vec<Waker>,
}

impl WriteBudget {
    /// Keep a full-size reserve for each control slot alongside the ordinary byte budget.
    fn fits(&self, kind: rpc::FrameKind, bytes: usize) -> bool {
        match kind {
            rpc::FrameKind::Ordinary => {
                self.ordinary_frames < QUEUE_CAPACITY
                    && bytes <= MAX_OUTPUT_BYTES - self.ordinary_bytes
            }
            rpc::FrameKind::Control => self.control_frames < QUEUE_CAPACITY,
        }
    }

    /// Charge queued and physically in-flight output to the same budget.
    fn retain(&mut self, kind: rpc::FrameKind, bytes: usize) {
        debug_assert!(self.fits(kind, bytes));
        match kind {
            rpc::FrameKind::Ordinary => {
                self.ordinary_frames += 1;
                self.ordinary_bytes += bytes;
            }
            rpc::FrameKind::Control => self.control_frames += 1,
        }
    }

    /// Return capacity when the writer finishes the frame and its delimiter.
    fn release(&mut self, kind: rpc::FrameKind, bytes: usize) -> Vec<Waker> {
        match kind {
            rpc::FrameKind::Ordinary => {
                self.ordinary_frames -= 1;
                self.ordinary_bytes -= bytes;
            }
            rpc::FrameKind::Control => self.control_frames -= 1,
        }
        std::mem::take(&mut self.waiting)
    }
}

/// Feed complete application frames into RPC while the local executor runs native calls.
fn main() -> Result<()> {
    let mut executor = LocalPool::new();
    let host = Host::new(executor.spawner());
    host.install(vec![counter()])?;
    let mut options = rpc::Options::new(PRINCIPAL.to_owned(), |service, key| {
        matches!(service, COUNTER | TYPED_COUNTER)
            && key.is_none_or(|key| key.first().is_some_and(|part| part != "denied"))
    });
    options.max_frame = MAX_FRAME;
    // The writer's shared budget covers channel entries and the active physical write.
    let (output, output_frames) = output_queue::channel::<(rpc::FrameKind, Vec<u8>)>();
    let retained = Arc::new(Mutex::new(WriteBudget::default()));
    let writing = retained.clone();
    let capacity = retained.clone();
    let (failure, failed) = oneshot::channel();
    let writer = std::thread::spawn(move || {
        let mut stdout = io::stdout().lock();
        while let Ok((kind, frame)) = output_frames.recv() {
            let result = stdout
                .write_all(&frame)
                .and_then(|()| stdout.write_all(b"\n"))
                .and_then(|()| stdout.flush());
            let waiting = writing.lock().unwrap().release(kind, frame.len() + 1);
            for waker in waiting {
                waker.wake();
            }
            if let Err(error) = result {
                let error = io_error(error);
                let _ = failure.send(error.clone());
                return Err(error);
            }
        }
        Ok(())
    });
    let connection = rpc::serve_with_backpressure(
        host.clone(),
        options,
        move |kind, bytes| {
            let capacity = capacity.clone();
            std::future::poll_fn(move |cx| {
                let mut budget = capacity.lock().unwrap();
                if budget.fits(kind, bytes.max(1) + 1) {
                    return Poll::Ready(Ok(()));
                }
                if !budget
                    .waiting
                    .iter()
                    .any(|waker| waker.will_wake(cx.waker()))
                {
                    budget.waiting.push(cx.waker().clone());
                }
                Poll::Pending
            })
        },
        move |kind, frame| {
            retained.lock().unwrap().retain(kind, frame.len() + 1);
            output
                .send((kind, frame))
                .map_err(|_| Error::invalid("stdio", "output writer stopped"))
        },
    );
    let (mut send, mut receive) = mpsc::channel(QUEUE_CAPACITY);
    let reader = std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut frame = Vec::new();
            // Limit allocation before a peer can complete an oversized frame.
            let read = (&mut input)
                .take((MAX_FRAME + 2) as u64)
                .read_until(b'\n', &mut frame);
            match read {
                Ok(0) => break,
                Ok(_) => {
                    if frame.last() == Some(&b'\n') {
                        frame.pop();
                    }
                    if frame.len() > MAX_FRAME {
                        let error = Error::new(
                            tembra::Code::Exhausted,
                            "frame_size",
                            "stdio frame exceeds the connection limit",
                        );
                        let _ = block_on(send.send(Err(error)));
                        break;
                    }
                    // Backpressure blocks this reader instead of retaining unlimited frames.
                    if block_on(send.send(Ok(frame))).is_err() {
                        break;
                    }
                }
                Err(error) => {
                    let _ = block_on(send.send(Err(io_error(error))));
                    break;
                }
            }
        }
    });
    let input = executor.run_until(async {
        let incoming = async {
            while let Some(frame) = receive.next().await {
                match frame {
                    Ok(frame) => connection.receive(&frame)?,
                    Err(error) => {
                        connection.close_with(error.clone());
                        return Err(error);
                    }
                }
            }
            Ok::<_, Error>(())
        }
        .fuse();
        let closed = connection.closed().fuse();
        let failed = failed.fuse();
        futures::pin_mut!(incoming, closed, failed);
        futures::select! {
            result = incoming => result.map(|()| true),
            () = closed => Ok(false),
            failure = failed => {
                let error = failure.unwrap_or_else(|_| Error::invalid("stdio", "output writer stopped"));
                connection.close_with(error.clone());
                Err(error)
            },
        }
    });
    connection.close();
    executor.run_until(connection.closed());
    let closed = executor.run_until(host.close());
    if matches!(input, Ok(true)) {
        reader.join().expect("the input reader must finish on EOF");
    }
    executor.run_until_stalled();
    let diagnostics = host.kernel().diagnostics();
    assert_eq!(diagnostics.references, 0);
    assert_eq!(diagnostics.calls, 0);
    assert_eq!(diagnostics.roots, 0);
    let cause = connection.close_cause();
    // End the output queue only after host work has settled and released its connection handles.
    drop(connection);
    if let Some(cause) = cause {
        return Err(cause);
    }
    closed?;
    if input? {
        // Clean input EOF drains accepted output; terminal failures never wait on a blocked writer.
        writer
            .join()
            .map_err(|_| Error::invalid("stdio", "output writer panicked"))??;
    }
    Ok(())
}

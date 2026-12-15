//! An on-demand native producer shared by the Rust and TypeScript RPC tests.
use super::Contract;
use futures::{channel::oneshot, task::AtomicWaker};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    rc::Rc,
    task::{Context, Poll},
    time::Instant,
};
use tembra::{
    Code, Error, Orb, Result, Service,
    portable::{ByteSource, ByteStream, Outcome, Payload},
};

pub const SERVICE: &str = "files::example:rpc-streams/files@1.0.0";
const INTERFACE: &str = "example:rpc-streams/files@1.0.0";
pub const CHUNK: u32 = 65_536;
pub const PANIC_AFTER_CHUNK: u32 = u32::MAX;

#[derive(Default)]
pub struct Stats {
    pub started: Cell<u32>,
    pub read: Cell<u32>,
    pub stopped: Cell<u32>,
    pub opening_deadline: Cell<Option<Instant>>,
    pub descendant_deadline: Cell<Option<Instant>>,
}

/// Supply bytes without reading or retaining the complete result.
pub fn orb(stats: Rc<Stats>) -> Orb {
    let contract = Contract::from_source(
        "streams.wit",
        include_str!("rpc-streams/streams.wit"),
        Some("provider"),
    )
    .unwrap();
    let prepared = contract.prepared().encode();
    let signatures = contract.prepared().service_signatures().unwrap();
    let observer = stats.clone();
    let descendant = stats.clone();
    Orb::new("files", 1)
        .service(
            Service::new(SERVICE, |_| Ok(()))
                .signature(Some(signatures[INTERFACE].clone()))
                .contract(INTERFACE, &prepared)
                .payload_method("read-file", move |_, context, payload| {
                    let stats = stats.clone();
                    async move {
                        let (length, fail, pause) = serde_json::from_value(payload.into_data()?)
                            .map_err(|error| Error::invalid("arguments", error.to_string()))?;
                        let deadline = context.deadline()?;
                        stats.opening_deadline.set(deadline);
                        if deadline.is_some() {
                            let child = context.get("stream-stats", vec!["main".into()], Default::default())?;
                            child.call::<_, ()>(&context, "record-deadline", ()).await?;
                        }
                        stats.started.set(stats.started.get() + 1);
                        let (close, closed) = oneshot::channel();
                        let settled = Rc::new(Settled {
                            done: Cell::new(false),
                            waker: AtomicWaker::new(),
                            stats: stats.clone(),
                        });
                        let mut head = Payload::data(Value::Null);
                        let index = head.attach_stream(ByteStream::new(Source {
                            length, fail, pause, offset: 0, close: Some(close), settled: settled.clone(),
                        }));
                        let head = head.map_value(|_| Ok(json!(index)));
                        Ok(Outcome::continuing(head, async move {
                            let _ = closed.await;
                            settled.stats.stopped.set(settled.stats.stopped.get() + 1);
                            settled.done.set(true);
                            settled.waker.wake();
                            Ok(())
                        }))
                    }
                }),
        )
        .service(
            Service::new("stream-stats", |_| Ok(()))
                .method("counts", move |_, _, (): ()| {
                    let stats = observer.clone();
                    async move { Ok(json!({"started":stats.started.get(),"read":stats.read.get(),"stopped":stats.stopped.get()})) }
                })
                .method("record-deadline", move |_, context, (): ()| {
                    let stats = descendant.clone();
                    async move {
                        stats.descendant_deadline.set(context.deadline()?);
                        Ok(())
                    }
                }),
        )
}

struct Settled {
    done: Cell<bool>,
    waker: AtomicWaker,
    stats: Rc<Stats>,
}

struct Source {
    length: u32,
    fail: Option<u32>,
    pause: Option<u32>,
    offset: u32,
    close: Option<oneshot::Sender<()>>,
    settled: Rc<Settled>,
}

impl ByteSource for Source {
    fn poll_next(&mut self, _: &mut Context<'_>) -> Poll<Option<Result<Vec<u8>>>> {
        assert!(
            self.fail != Some(PANIC_AFTER_CHUNK) || self.offset != CHUNK,
            "fixture producer panicked after sending data"
        );
        if self.fail == Some(self.offset) {
            return Poll::Ready(Some(Err(Error::new(
                Code::Unavailable,
                "file_read",
                "fixture read failed",
            ))));
        }
        if self.pause == Some(self.offset) {
            return Poll::Pending;
        }
        if self.offset == self.length {
            return Poll::Ready(None);
        }
        let end = (self.offset + CHUNK).min(self.length);
        let chunk = (self.offset..end)
            .map(|offset| (offset % 251) as u8)
            .collect();
        self.offset = end;
        self.settled
            .stats
            .read
            .set(self.settled.stats.read.get() + 1);
        Poll::Ready(Some(Ok(chunk)))
    }

    fn close(&mut self) {
        if let Some(close) = self.close.take() {
            let _ = close.send(());
        }
    }

    fn poll_closed(&mut self, cx: &mut Context<'_>) -> Poll<Result<()>> {
        self.settled.waker.register(cx.waker());
        if self.settled.done.get() {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }
}

//! Outgoing requests wait for admission before consuming queue or request credit.
use super::*;
use std::{collections::BTreeSet, rc::Weak};

/// Keep captured JSON and the position of its provisional protocol ID.
struct Frame {
    bytes: Vec<u8>,
    id: u64,
}

impl Frame {
    /// Encode the envelope with the ID first so delivery can replace it without recapturing arguments.
    fn new(id: u64, op: &str, payload: Value, limit: usize) -> Result<Self> {
        #[derive(serde::Serialize)]
        struct Envelope<'a> {
            id: u64,
            op: &'a str,
            payload: Value,
        }
        let bytes = encode(&Envelope { id, op, payload }, limit)?;
        Ok(Self { bytes, id })
    }

    /// Set the final ID and check the size against the current negotiated limit.
    fn bind(mut self, id: u64, limit: usize) -> Result<Vec<u8>> {
        if id != self.id {
            let start = br#"{"id":"#.len();
            let end = start + self.id.to_string().len();
            self.bytes.splice(start..end, id.to_string().bytes());
        }
        if self.bytes.len() > limit {
            return Err(size_error());
        }
        Ok(self.bytes)
    }
}

pub(super) struct Request {
    delivery: Rc<Cell<Option<u64>>>,
    pub acquire: bool,
    pub stream: bool,
    pub response: Option<oneshot::Sender<Result<Response>>>,
}

type Work = (Frame, Request);

/// Hold captured work in its calling future until queue or request credit is available.
struct Submission {
    bytes: usize,
    stream: bool,
    work: RefCell<Option<Work>>,
}

pub(super) struct Window {
    pub limit: usize,
    pub active: BTreeMap<u64, Request>,
    streams: BTreeSet<u64>,
    max_streams: usize,
    waiting: BTreeMap<u64, Work>,
    blocked: BTreeMap<u64, Weak<Submission>>,
    bytes: usize,
    max_count: usize,
    max_bytes: usize,
    draining: bool,
}

impl Window {
    /// Keep a window closed until its receiving limit is announced.
    pub fn new(max_count: usize, max_bytes: usize, max_streams: usize) -> Self {
        Self {
            limit: 0,
            active: BTreeMap::new(),
            streams: BTreeSet::new(),
            max_streams,
            waiting: BTreeMap::new(),
            blocked: BTreeMap::new(),
            bytes: 0,
            max_count,
            max_bytes,
            draining: false,
        }
    }

    /// Admit a release within the independent cleanup budget.
    fn submit_release(&mut self, local: u64, frame: Frame, request: Request) -> Result<()> {
        if self.active.len().saturating_add(self.waiting.len()) >= self.limit
            && frame.bytes.len() > self.max_bytes.saturating_sub(self.bytes)
        {
            return Err(size_error());
        }
        self.bytes += frame.bytes.len();
        self.waiting.insert(local, (frame, request));
        Ok(())
    }

    /// Remove unsent work and return any queue credit it actually held.
    fn remove(&mut self, local: u64) -> bool {
        self.blocked.remove(&local).is_some() || self.take_waiting(local).is_some()
    }

    /// Transfer an admitted frame out of the byte budget exactly once.
    fn take_waiting(&mut self, local: u64) -> Option<Work> {
        let (frame, request) = self.waiting.remove(&local)?;
        self.bytes -= frame.bytes.len();
        Some((frame, request))
    }

    /// Check the additional slot a stream call needs to reserve.
    fn can_open(&self, stream: bool) -> bool {
        !stream || self.streams.len() < self.max_streams
    }

    /// Fill the queue in submission order, allowing an oversized frame to occupy it alone.
    fn admit(&mut self) {
        while self.waiting.len() < self.max_count {
            let Some((&local, submission)) = self.blocked.first_key_value() else {
                break;
            };
            let submission = submission.upgrade().expect("live waiting caller");
            if !self.waiting.is_empty()
                && submission.bytes > self.max_bytes.saturating_sub(self.bytes)
            {
                break;
            }
            self.blocked.remove(&local);
            self.bytes += submission.bytes;
            let work = submission.work.borrow_mut().take().expect("unsent work");
            self.waiting.insert(local, work);
        }
    }

    /// Send the oldest eligible request, including direct sends around a full stream window.
    fn next(&mut self) -> Option<Work> {
        self.admit();
        if self.active.len() >= self.limit {
            return None;
        }
        if let Some((&local, _)) = self
            .waiting
            .iter()
            .find(|(_, (_, req))| self.can_open(req.stream))
        {
            return self.take_waiting(local);
        }
        let (&local, submission) = self.blocked.iter().find_map(|(local, submission)| {
            let submission = submission.upgrade().expect("live waiting caller");
            self.can_open(submission.stream)
                .then_some((local, submission))
        })?;
        self.blocked.remove(&local);
        submission.work.borrow_mut().take()
    }

    /// Reserve both slots before the transport can respond synchronously.
    fn start(&mut self, id: u64, request: Request) {
        if request.stream {
            self.streams.insert(id);
        }
        request.delivery.set(Some(id));
        self.active.insert(id, request);
    }

    /// Return a reservation after an initial refusal or a published stream's terminal frame.
    pub fn finish_stream(&mut self, id: u64) -> bool {
        self.streams.remove(&id)
    }

    /// Detect frames for requests that have yet to publish an initial result.
    pub fn contains(&self, id: u64) -> bool {
        self.active.contains_key(&id)
    }

    /// Discard queued frames and wake every waiter with the transport's cause.
    pub fn close(&mut self, error: &Error) {
        let waiting = std::mem::take(&mut self.waiting);
        let blocked = std::mem::take(&mut self.blocked);
        let active = std::mem::take(&mut self.active);
        self.streams.clear();
        self.bytes = 0;
        for mut request in waiting
            .into_values()
            .chain(
                blocked
                    .into_values()
                    .filter_map(|submission| submission.upgrade()?.work.borrow_mut().take()),
            )
            .map(|(_, request)| request)
            .chain(active.into_values())
        {
            if let Some(send) = request.response.take() {
                let _ = send.send(Err(error.clone()));
            }
        }
    }
}

pub(super) struct Waiter<'a> {
    pub peer: &'a Peer,
    pub local: u64,
    pub delivery: Rc<Cell<Option<u64>>>,
    pub release: bool,
}

impl Drop for Waiter<'_> {
    /// Cancel delivered work or return the queue budget if delivery never started.
    fn drop(&mut self) {
        let Some(id) = self.delivery.get() else {
            let removed = self
                .peer
                .window(self.release)
                .borrow_mut()
                .remove(self.local);
            if removed {
                self.peer.drain(self.release);
            }
            return;
        };
        let cancelled = self
            .peer
            .window(self.release)
            .borrow_mut()
            .active
            .get_mut(&id)
            .is_some_and(|request| request.response.take().is_some());
        if cancelled && self.peer.check().is_ok() {
            let _ = self
                .peer
                .control(json!({"op":"cancel","payload":{"id":id}}));
        }
    }
}

/// Keep the acquisition's ownership until the waiting future actually receives its result.
pub(super) struct Acquired {
    reference: u64,
    value: Option<Value>,
    peer: std::rc::Weak<Peer>,
}

impl Acquired {
    /// Transfer the wire reference to the caller.
    pub fn take(mut self) -> Value {
        self.value.take().expect("one acquisition result")
    }
}

impl Drop for Acquired {
    /// Release a reply that arrived before its future was dropped.
    fn drop(&mut self) {
        if self.value.is_some()
            && let Some(peer) = self.peer.upgrade()
            && peer.check().is_ok()
            && let Err(error) = peer.release_late(self.reference)
        {
            peer.close(error);
        }
    }
}

impl Peer {
    /// Capture bytes before waiting for a window slot, then keep cancellation tied to the waiter.
    pub(super) async fn request(
        self: &Rc<Self>,
        op: &str,
        payload: Value,
        stream: bool,
    ) -> Result<Response> {
        self.check()?;
        let (send, receive) = oneshot::channel();
        let release = op == "release";
        let delivery = Rc::new(Cell::new(None));
        let frame = Frame::new(self.next_wire()?, op, payload, self.frame.get())?;
        let local = self.allocate_local();
        let request = Request {
            acquire: op == "get",
            stream,
            response: Some(send),
            delivery: delivery.clone(),
        };
        let mut submission = None;
        if release {
            self.releases
                .borrow_mut()
                .submit_release(local, frame, request)?;
        } else {
            let mut window = self.ordinary.borrow_mut();
            if stream && window.max_streams == 0 {
                return Err(Error::new(Code::Exhausted, "streams", "open stream limit"));
            }
            let work = Rc::new(Submission {
                bytes: frame.bytes.len(),
                stream,
                work: RefCell::new(Some((frame, request))),
            });
            window.blocked.insert(local, Rc::downgrade(&work));
            submission = Some(work);
        }
        let _waiter = Waiter {
            peer: self,
            local,
            release,
            delivery,
        };
        self.drain(release);
        let result = receive.await.unwrap_or_else(|_| Err(gone()));
        drop(submission);
        result
    }

    /// Deliver a reply after removing its slot so transport re-entry sees available capacity.
    pub(super) fn reply(self: &Rc<Self>, frame: Value) -> Result<()> {
        let id = wire_id(&frame["id"])?;
        let mut request = self.ordinary.borrow_mut().active.remove(&id);
        let release = request.is_none();
        if release {
            request = self.releases.borrow_mut().active.remove(&id);
        }
        let Some(request) = request else {
            return Ok(());
        };
        let response = self.decode_reply(id, frame, &request);
        let malformed = response.as_ref().err().cloned();
        if request.stream && matches!(&response, Ok(Err(_))) {
            self.ordinary.borrow_mut().finish_stream(id);
        }
        if let Some(send) = request.response {
            let _ = send.send(response.flatten());
        } else {
            drop(response);
        }
        if let Some(error) = malformed {
            return Err(error);
        }
        self.drain(release);
        Ok(())
    }

    /// Check the envelope before handing a portable result or typed refusal to the waiter.
    fn decode_reply(
        self: &Rc<Self>,
        id: u64,
        mut frame: Value,
        request: &Request,
    ) -> Result<Result<Response>> {
        if let Some(error) = frame.get("error") {
            return Ok(Err(wire_error(error)?));
        }
        let value = frame
            .as_object_mut()
            .and_then(|frame| frame.remove("ok"))
            .ok_or_else(|| invalid("missing RPC result"))?;
        if request.stream {
            return Ok(Ok(Response::Stream(self.open_stream(id, &value)?)));
        }
        if request.acquire {
            return Ok(Ok(Response::Acquired(Acquired {
                reference: wire_id(&value["reference"])?,
                value: Some(value),
                peer: Rc::downgrade(self),
            })));
        }
        Ok(Ok(Response::Value(value)))
    }

    /// Queue a late acquisition's release with independent cleanup capacity.
    fn release_late(&self, reference: u64) -> Result<()> {
        let frame = Frame::new(
            self.next_wire()?,
            "release",
            json!({"reference": reference}),
            self.frame.get(),
        )?;
        self.releases.borrow_mut().submit_release(
            self.allocate_local(),
            frame,
            Request {
                acquire: false,
                stream: false,
                response: None,
                delivery: Rc::new(Cell::new(None)),
            },
        )?;
        self.drain(true);
        self.check()
    }

    /// Peek at the next protocol ID without spending it on unsent work.
    fn next_wire(&self) -> Result<u64> {
        let id = self.next_wire.get() + 1;
        if id > MAX_ID {
            return Err(Error::new(
                Code::Exhausted,
                "request_ids",
                "request id limit",
            ));
        }
        Ok(id)
    }

    /// Identify a submission locally until it enters the transport.
    fn allocate_local(&self) -> u64 {
        let local = self.next_local.get() + 1;
        self.next_local.set(local);
        local
    }

    /// Recheck prepared frames after negotiation and enter the transport without holding a borrow.
    pub(super) fn drain(&self, release: bool) {
        let window = self.window(release);
        if window.borrow().draining {
            return;
        }
        window.borrow_mut().draining = true;
        loop {
            let work = window.borrow_mut().next();
            let Some((frame, request)) = work else {
                break;
            };
            let prepared = self
                .next_wire()
                .and_then(|id| frame.bind(id, self.frame.get()).map(|frame| (id, frame)));
            let (id, frame) = match prepared {
                Ok(prepared) => prepared,
                Err(error) => {
                    if let Some(send) = request.response {
                        let _ = send.send(Err(error));
                        continue;
                    }
                    self.close(error);
                    break;
                }
            };
            window.borrow_mut().start(id, request);
            self.next_wire.set(id);
            if self.send(frame, release).is_err() {
                break;
            }
        }
        window.borrow_mut().draining = false;
    }
}

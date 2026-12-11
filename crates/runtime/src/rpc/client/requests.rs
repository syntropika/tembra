//! Outgoing requests keep captured frames in a byte-bounded FIFO until admitted.
use super::*;
use std::collections::BTreeSet;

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

pub(super) struct Window {
    pub limit: usize,
    pub active: BTreeMap<u64, Request>,
    streams: BTreeSet<u64>,
    max_streams: usize,
    waiting: BTreeMap<u64, (Frame, Request)>,
    reserved: BTreeMap<u64, (Frame, Request)>,
    reserved_streams: usize,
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
            reserved: BTreeMap::new(),
            reserved_streams: 0,
            bytes: 0,
            max_count,
            max_bytes,
            draining: false,
        }
    }

    /// Reserve eligible work even during reentry, and budget only work waiting for capacity.
    fn submit(&mut self, local: u64, frame: Frame, request: Request) -> Result<()> {
        if request.stream && self.max_streams == 0 {
            return Err(Error::new(Code::Exhausted, "streams", "open stream limit"));
        }
        if self.can_start(&request) && self.next_waiting().is_none() {
            self.reserved_streams += usize::from(request.stream);
            self.reserved.insert(local, (frame, request));
            return Ok(());
        }
        if self.waiting.len() >= self.max_count {
            return Err(Error::new(
                Code::Exhausted,
                "pending_requests",
                "queued request limit",
            ));
        }
        if frame.bytes.len() > self.max_bytes - self.bytes {
            return Err(size_error());
        }
        self.bytes += frame.bytes.len();
        self.waiting.insert(local, (frame, request));
        Ok(())
    }

    /// Return the capacity of an unsent frame, including a reentrant reservation.
    fn take(&mut self, local: u64) -> Option<(Frame, Request)> {
        if let Some((frame, request)) = self.reserved.remove(&local) {
            self.reserved_streams -= usize::from(request.stream);
            return Some((frame, request));
        }
        let (frame, request) = self.waiting.remove(&local)?;
        self.bytes -= frame.bytes.len();
        Some((frame, request))
    }

    /// Check both slots that a stream call needs to reserve.
    fn can_start(&self, request: &Request) -> bool {
        self.active.len() + self.reserved.len() < self.limit
            && (!request.stream || self.streams.len() + self.reserved_streams < self.max_streams)
    }

    /// Find the oldest eligible request so stream saturation cannot block ordinary calls.
    fn next_waiting(&self) -> Option<u64> {
        if self.active.len() + self.reserved.len() >= self.limit {
            return None;
        }
        self.waiting
            .iter()
            .find_map(|(&id, (_, request))| self.can_start(request).then_some(id))
    }

    /// Send reserved work first, then transfer newly eligible work out of the byte budget.
    fn next(&mut self) -> Option<(Frame, Request)> {
        let local = self
            .reserved
            .keys()
            .next()
            .copied()
            .or_else(|| self.next_waiting())?;
        self.take(local)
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
        let reserved = std::mem::take(&mut self.reserved);
        let active = std::mem::take(&mut self.active);
        self.reserved_streams = 0;
        self.streams.clear();
        self.bytes = 0;
        for mut request in waiting
            .into_values()
            .chain(reserved.into_values())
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
            self.peer.window(self.release).borrow_mut().take(self.local);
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
        let local = self.submit(
            op,
            payload,
            Request {
                acquire: op == "get",
                stream,
                response: Some(send),
                delivery: delivery.clone(),
            },
        )?;
        let _waiter = Waiter {
            peer: self,
            local,
            release,
            delivery,
        };
        self.drain(release);
        receive.await.unwrap_or_else(|_| Err(gone()))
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
        self.submit(
            "release",
            json!({"reference": reference}),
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

    /// Capture the frame and identify it locally until it enters the transport.
    fn submit(&self, op: &str, payload: Value, request: Request) -> Result<u64> {
        let frame = Frame::new(self.next_wire()?, op, payload, self.frame.get())?;
        let local = self.next_local.get() + 1;
        self.next_local.set(local);
        self.window(op == "release")
            .borrow_mut()
            .submit(local, frame, request)?;
        Ok(local)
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
            if self.send(frame).is_err() {
                break;
            }
        }
        window.borrow_mut().draining = false;
    }
}

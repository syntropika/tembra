//! Outgoing requests keep captured frames in a byte-bounded FIFO until admitted.
use super::*;

pub(super) struct Request {
    pub acquire: bool,
    pub stream: bool,
    pub response: Option<oneshot::Sender<Result<Response>>>,
}

pub(super) struct Window {
    pub limit: usize,
    pub active: BTreeMap<u64, Request>,
    waiting: BTreeMap<u64, (Vec<u8>, Request)>,
    bytes: usize,
    max_count: usize,
    max_bytes: usize,
    draining: bool,
}

impl Window {
    /// Keep a window closed until its receiving limit is announced.
    pub fn new(max_count: usize, max_bytes: usize) -> Self {
        Self {
            limit: 0,
            active: BTreeMap::new(),
            waiting: BTreeMap::new(),
            bytes: 0,
            max_count,
            max_bytes,
            draining: false,
        }
    }

    /// Capture work in order, spending queue capacity only if it cannot be sent immediately.
    pub fn submit(&mut self, id: u64, frame: Vec<u8>, request: Request) -> Result<()> {
        if self.draining || !self.waiting.is_empty() || self.active.len() >= self.limit {
            if self.waiting.len() >= self.max_count {
                return Err(Error::new(
                    Code::Exhausted,
                    "pending_requests",
                    "queued request limit",
                ));
            }
            if frame.len() > self.max_bytes - self.bytes {
                return Err(size_error());
            }
        }
        self.bytes += frame.len();
        self.waiting.insert(id, (frame, request));
        Ok(())
    }

    /// Return the byte budget of an unsent frame.
    fn take(&mut self, id: u64) -> Option<(Vec<u8>, Request)> {
        let (frame, request) = self.waiting.remove(&id)?;
        self.bytes -= frame.len();
        Some((frame, request))
    }

    /// Return the next waiting ID once a slot is available.
    fn next(&self) -> Option<u64> {
        (self.active.len() < self.limit)
            .then(|| self.waiting.first_key_value().map(|(id, _)| *id))
            .flatten()
    }

    /// Detect frames for requests that have yet to publish an initial result.
    pub fn contains(&self, id: u64) -> bool {
        self.active.contains_key(&id) || self.waiting.contains_key(&id)
    }

    /// Discard queued frames and wake every waiter with the transport's cause.
    pub fn close(&mut self, error: &Error) {
        let waiting = std::mem::take(&mut self.waiting);
        let active = std::mem::take(&mut self.active);
        self.bytes = 0;
        for mut request in waiting
            .into_values()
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
    pub id: u64,
    pub release: bool,
}

impl Drop for Waiter<'_> {
    /// Cancel delivered work or return the queue budget if delivery never started.
    fn drop(&mut self) {
        let delivered = {
            let mut window = self.peer.window(self.release).borrow_mut();
            if window.take(self.id).is_some() {
                return;
            }
            window
                .active
                .get_mut(&self.id)
                .is_some_and(|request| request.response.take().is_some())
        };
        if delivered && self.peer.check().is_ok() {
            let _ = self
                .peer
                .control(json!({"op":"cancel","payload":{"id":self.id}}));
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
        let id = self.next.get() + 1;
        if id > MAX_ID {
            return Err(Error::new(
                Code::Exhausted,
                "request_ids",
                "request id limit",
            ));
        }
        self.next.set(id);
        let frame = encode(
            &json!({"id": id, "op": op, "payload": payload}),
            self.frame.get(),
        )?;
        let (send, receive) = oneshot::channel();
        let release = op == "release";
        self.window(release).borrow_mut().submit(
            id,
            frame,
            Request {
                acquire: op == "get",
                stream,
                response: Some(send),
            },
        )?;
        let _waiter = requests::Waiter {
            peer: self,
            id,
            release,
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
        let id = self.next.get() + 1;
        if id > MAX_ID {
            return Err(Error::new(
                Code::Exhausted,
                "request_ids",
                "request id limit",
            ));
        }
        self.next.set(id);
        let frame = encode(
            &json!({"id": id, "op":"release", "payload":{"reference": reference}}),
            self.frame.get(),
        )?;
        self.releases.borrow_mut().submit(
            id,
            frame,
            Request {
                acquire: false,
                stream: false,
                response: None,
            },
        )?;
        self.drain(true);
        self.check()
    }

    /// Recheck prepared frames after negotiation and enter the transport without holding a borrow.
    pub(super) fn drain(&self, release: bool) {
        let window = self.window(release);
        if window.borrow().draining {
            return;
        }
        window.borrow_mut().draining = true;
        loop {
            let work = {
                let mut window = window.borrow_mut();
                window
                    .next()
                    .and_then(|id| window.take(id).map(|(frame, request)| (id, frame, request)))
            };
            let Some((id, frame, request)) = work else {
                break;
            };
            if frame.len() > self.frame.get() {
                if let Some(send) = request.response {
                    let _ = send.send(Err(size_error()));
                } else {
                    self.close(size_error());
                    break;
                }
                continue;
            }
            window.borrow_mut().active.insert(id, request);
            if self.send(frame).is_err() {
                break;
            }
        }
        window.borrow_mut().draining = false;
    }
}

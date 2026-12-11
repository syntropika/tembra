//! Outgoing requests keep captured frames in a byte-bounded FIFO until admitted.
use super::*;
use std::collections::BTreeSet;

pub(super) struct Request {
    pub acquire: bool,
    pub stream: bool,
    pub response: Option<oneshot::Sender<Result<Response>>>,
}

pub(super) struct Window {
    pub limit: usize,
    pub active: BTreeMap<u64, Request>,
    streams: BTreeSet<u64>,
    max_streams: usize,
    waiting: BTreeMap<u64, (Vec<u8>, Request)>,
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
            bytes: 0,
            max_count,
            max_bytes,
            draining: false,
        }
    }

    /// Capture work in order, spending queue capacity only if it cannot be sent immediately.
    pub fn submit(&mut self, id: u64, frame: Vec<u8>, request: Request) -> Result<()> {
        if request.stream && self.max_streams == 0 {
            return Err(Error::new(Code::Exhausted, "streams", "open stream limit"));
        }
        if self.draining || !self.can_start(&request) || self.next_id().is_some() {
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

    /// Check both slots that a stream call needs to enter the transport.
    fn can_start(&self, request: &Request) -> bool {
        self.active.len() < self.limit && (!request.stream || self.streams.len() < self.max_streams)
    }

    /// Find the oldest eligible request so stream saturation cannot block ordinary calls.
    fn next_id(&self) -> Option<u64> {
        if self.active.len() >= self.limit {
            return None;
        }
        self.waiting
            .iter()
            .find_map(|(&id, (_, request))| self.can_start(request).then_some(id))
    }

    /// Transfer the next eligible frame out of the byte budget.
    fn next(&mut self) -> Option<(u64, Vec<u8>, Request)> {
        let id = self.next_id()?;
        let (frame, request) = self.take(id)?;
        Some((id, frame, request))
    }

    /// Reserve both slots before the transport can respond synchronously.
    fn start(&mut self, id: u64, request: Request) {
        if request.stream {
            self.streams.insert(id);
        }
        self.active.insert(id, request);
    }

    /// Return a reservation after an initial refusal or a published stream's terminal frame.
    pub fn finish_stream(&mut self, id: u64) -> bool {
        self.streams.remove(&id)
    }

    /// Detect frames for requests that have yet to publish an initial result.
    pub fn contains(&self, id: u64) -> bool {
        self.active.contains_key(&id) || self.waiting.contains_key(&id)
    }

    /// Discard queued frames and wake every waiter with the transport's cause.
    pub fn close(&mut self, error: &Error) {
        let waiting = std::mem::take(&mut self.waiting);
        let active = std::mem::take(&mut self.active);
        self.streams.clear();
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
            let work = window.borrow_mut().next();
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
            window.borrow_mut().start(id, request);
            if self.send(frame).is_err() {
                break;
            }
        }
        window.borrow_mut().draining = false;
    }
}

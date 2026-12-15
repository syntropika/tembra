//! Native handles and cooperative opener cancellation.

use super::*;

/// A cooperative cancellation signal. Cancellation does not acknowledge physical settlement.
#[derive(Clone)]
pub struct Cancellation(pub(super) Rc<CancellationState>);

pub(super) struct CancellationState {
    cancelled: Cell<Option<std::time::Instant>>,
    /// Why it was cancelled; an invocation's signal names its root or its own call.
    reason: Cell<&'static str>,
    send: RefCell<Option<oneshot::Sender<()>>>,
    wait: Shared<LocalBoxFuture<'static, ()>>,
}

/// Resource openers use the same cooperative signal as contexts and declared tasks.
pub type ResourceSignal = Cancellation;

impl Cancellation {
    pub(super) fn new(reason: &'static str) -> Self {
        let (send, receive) = oneshot::channel();
        Self(Rc::new(CancellationState {
            cancelled: Cell::new(None),
            reason: Cell::new(reason),
            send: RefCell::new(Some(send)),
            wait: async move {
                let _ = receive.await;
            }
            .boxed_local()
            .shared(),
        }))
    }

    pub(super) fn cancel(&self) {
        self.cancel_because(self.0.reason.get());
    }

    /// Cancel for `reason`, unless already cancelled for another one.
    pub(super) fn cancel_because(&self, reason: &'static str) {
        if self.0.cancelled.get().is_none() {
            self.0.reason.set(reason);
            self.0.cancelled.set(Some(std::time::Instant::now()));
            if let Some(send) = self.0.send.borrow_mut().take() {
                let _ = send.send(());
            }
        }
    }

    /// Report the first cause even if the driver observes both at the same time.
    #[doc(hidden)]
    pub fn check_deadline(&self, deadline: Option<std::time::Instant>) -> Result<()> {
        if deadline.is_some_and(|at| {
            std::time::Instant::now() >= at
                && self
                    .0
                    .cancelled
                    .get()
                    .is_none_or(|cancelled| cancelled >= at)
        }) {
            return Err(Error::new(
                core::Code::Expired,
                Reason::Deadline,
                "the call deadline elapsed",
            ));
        }
        self.check()
    }

    /// Check whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.get().is_some()
    }

    /// Reject work after cancellation was requested.
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(Error::new(
                core::Code::Cancelled,
                self.0.reason.get(),
                "operation was cancelled",
            ))
        } else {
            Ok(())
        }
    }

    /// Wait for cancellation without ending physical work.
    pub async fn cancelled(&self) {
        self.0.wait.clone().await;
    }
}

#[derive(Clone)]
pub struct ResourceKey {
    pub(super) host: Host,
    pub(super) id: core::Id,
    /// The name it is declared under, which a refusal of its value names.
    pub(super) name: Rc<str>,
    pub(super) version: u32,
}

pub struct Resource<T> {
    pub(super) key: ResourceKey,
    pub(super) marker: std::marker::PhantomData<T>,
}
impl<T: 'static> Resource<T> {
    /// Read the typed resource identity for explicit dependency declarations.
    pub fn key(&self) -> ResourceKey {
        self.key.clone()
    }

    /// Resolve the opened value under this resource's ownership: a value the host released reads
    /// as gone, one of another Rust type is refused.
    pub fn value(&self) -> Result<Rc<T>> {
        let host = &self.key.host;
        let id = host.kernel().resource_value(self.key.id)?;
        let value = host
            .0
            .values
            .borrow()
            .get(&id)
            .map(|record| record.value.clone())
            .ok_or_else(|| {
                Error::new(
                    core::Code::Gone,
                    Reason::Resource,
                    format!("the value of the resource `{}` was released", self.key.name),
                )
            })?;
        value.downcast().map_err(|_| {
            Error::invalid(
                Reason::RustType,
                format!(
                    "the resource `{}` holds a value of another Rust type than the one it is \
                         read as",
                    self.key.name
                ),
            )
        })
    }
}

impl<T> Clone for Resource<T> {
    fn clone(&self) -> Self {
        Self {
            key: self.key.clone(),
            marker: std::marker::PhantomData,
        }
    }
}
impl<T> Resource<T> {
    /// Read the declared resource contract version.
    pub fn version(&self) -> u32 {
        self.key.version
    }
}

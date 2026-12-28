//! One private response per request, separate from regular inbox traffic.
use super::{Identity, LocalRouter, Mailbox, Message, Route};
use std::sync::{Mutex, atomic::AtomicBool};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, timeout_at},
};
use toma_core::{Error, Result};

/// A host-selected pair of live endpoints. Rebinding either address never
/// redirects requests from an existing channel to a new mailbox.
#[derive(Clone)]
pub struct RequestChannel {
    router: LocalRouter,
    source: Identity,
    target: Identity,
}

/// IDs come from the same router. They are not durable idempotency keys.
pub struct MailboxReply {
    pub request_id: u64,
    pub reply_id: u64,
    pub body: String,
}

pub(super) struct ReplySlot {
    pub(super) source: Identity,
    tx: Mutex<Option<oneshot::Sender<MailboxReply>>>,
}

impl Mailbox {
    /// Keep both host-bound mailboxes alive while using this channel.
    pub fn request_channel(&self, target: &Mailbox) -> Result<RequestChannel> {
        Ok(RequestChannel {
            router: self.router.clone(),
            source: self.router.identify(self)?,
            target: self.router.identify(target)?,
        })
    }
}

impl Message {
    /// A caller that stops waiting closes its private reply slot. An already
    /// running recipient must still reconcile any side effects it started.
    pub fn is_cancelled(&self) -> bool {
        self.route.direct.as_ref().is_some_and(|slot| {
            slot.tx.lock().map_or(true, |tx| {
                tx.as_ref().is_some_and(oneshot::Sender::is_closed)
            })
        })
    }
}

impl RequestChannel {
    pub fn tenant(&self) -> &str {
        &self.router.0.tenant
    }

    /// Reserve immediately or return Full. The absolute deadline covers both
    /// queue wait and the single reply. Dropping this future abandons the slot.
    pub async fn request(&self, body: String, deadline: Instant) -> Result<MailboxReply> {
        if body.len() > super::MAX_MESSAGE_BYTES {
            return Err(Error::InvalidInput);
        }
        if Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        let (tx, rx) = oneshot::channel();
        let id = {
            let map = self
                .router
                .0
                .senders
                .lock()
                .map_err(|_| Error::Unavailable)?;
            let live = |identity: &Identity| {
                map.get(&identity.name)
                    .filter(|e| std::sync::Arc::ptr_eq(&e.marker, &identity.marker))
                    .ok_or(Error::Unavailable)
            };
            live(&self.source)?;
            let endpoint = live(&self.target)?;
            let permit = endpoint.tx.try_reserve().map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => Error::Full,
                mpsc::error::TrySendError::Closed(_) => Error::Unavailable,
            })?;
            let id = self.router.issue()?;
            if Instant::now() >= deadline {
                return Err(Error::Timeout);
            }
            permit.send(Message {
                id,
                tenant: self.tenant().into(),
                from: self.source.name.clone(),
                to: self.target.name.clone(),
                correlation_id: None,
                body,
                route: Route {
                    source: self.source.marker.clone(),
                    destination: self.target.marker.clone(),
                    request: Some(id),
                    replied: AtomicBool::new(false),
                    direct: Some(ReplySlot {
                        source: self.source.clone(),
                        tx: Mutex::new(Some(tx)),
                    }),
                    expires: Some(deadline),
                },
            });
            id
        };
        let result = timeout_at(deadline, rx).await;
        if Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        let reply = result
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Unavailable)?;
        if reply.request_id != id {
            return Err(Error::Protocol);
        }
        Ok(reply)
    }
}

impl ReplySlot {
    pub(super) fn reply(&self, mailbox: &Mailbox, request: &Message, body: String) -> Result<u64> {
        if request.from != self.source.name {
            return Err(Error::Denied);
        }
        if body.len() > super::MAX_MESSAGE_BYTES {
            return Err(Error::InvalidInput);
        }
        mailbox.router.live(&self.source)?;
        let mut tx = self.tx.lock().map_err(|_| Error::Unavailable)?;
        if request.is_expired() {
            return Err(Error::Timeout);
        }
        let sender = tx.take().ok_or(Error::Conflict)?;
        let reply_id = mailbox.router.issue()?;
        sender
            .send(MailboxReply {
                request_id: request.id,
                reply_id,
                body,
            })
            .map_err(|_| Error::Unavailable)?;
        Ok(reply_id)
    }
}

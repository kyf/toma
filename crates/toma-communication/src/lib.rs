//! In-process transport. Only trusted host code creates tenant routers and binds addresses.
mod call;
pub use call::{MailboxReply, RequestChannel};
mod handoff;
mod topic;
pub use handoff::{LocalSession, SessionAction, SessionTurn};
pub use topic::{LocalTopic, Publication, Subscription, TopicAction};

use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc::{self, Receiver, Sender};
use tokio::time::Instant;
use toma_core::{Error, Result};

const MAX_MESSAGE_BYTES: usize = 65_536;

// A fresh marker for every bind. Holding it does not keep a channel open.
// Message fields remain readable. Reply routing never trusts them in isolation.
struct Route {
    source: Arc<()>,
    destination: Arc<()>,
    request: Option<u64>,
    replied: AtomicBool,
    direct: Option<call::ReplySlot>,
    expires: Option<Instant>,
}
#[derive(Clone)]
struct Endpoint {
    tx: Sender<Message>,
    marker: Arc<()>,
}

pub struct Message {
    pub id: u64,
    pub tenant: String,
    pub from: String,
    pub to: String,
    pub correlation_id: Option<u64>,
    pub body: String,
    route: Route,
}

impl Message {
    /// Absolute local deadline inherited by a reply. A transport must never
    /// grant another full TTL after waiting in a queue.
    pub fn expires_at(&self) -> Option<Instant> {
        self.route.expires
    }

    pub fn is_expired(&self) -> bool {
        self.route
            .expires
            .is_some_and(|deadline| Instant::now() >= deadline)
    }
}
impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message")
            .field("id", &self.id)
            .field("correlation_id", &self.correlation_id)
            .field("bytes", &self.body.len())
            .finish_non_exhaustive()
    }
}
impl PartialEq for Message {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.tenant == other.tenant
            && self.from == other.from
            && self.to == other.to
            && self.correlation_id == other.correlation_id
            && self.body == other.body
            && Arc::ptr_eq(&self.route.source, &other.route.source)
            && Arc::ptr_eq(&self.route.destination, &other.route.destination)
    }
}
impl Eq for Message {}

struct State {
    tenant: String,
    senders: Mutex<HashMap<String, Endpoint>>,
    sessions: Mutex<HashSet<String>>,
    next: AtomicU64,
}
#[derive(Clone)]
pub struct LocalRouter(Arc<State>);
pub struct Mailbox {
    name: String,
    router: LocalRouter,
    rx: Receiver<Message>,
    marker: Arc<()>,
}

#[derive(Clone)]
struct Identity {
    name: String,
    marker: Arc<()>,
}

impl Identity {
    fn matches(&self, endpoint: &Mailbox) -> bool {
        Arc::ptr_eq(&self.marker, &endpoint.marker)
    }
}

impl LocalRouter {
    fn issue(&self) -> Result<u64> {
        self.0
            .next
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Error::Full)
    }

    fn identify(&self, endpoint: &Mailbox) -> Result<Identity> {
        if !Arc::ptr_eq(&self.0, &endpoint.router.0) {
            return Err(Error::Denied);
        }
        Ok(Identity {
            name: endpoint.name.clone(),
            marker: endpoint.marker.clone(),
        })
    }

    fn live(&self, identity: &Identity) -> Result<()> {
        let senders = self.0.senders.lock().map_err(|_| Error::Unavailable)?;
        if senders
            .get(&identity.name)
            .is_some_and(|e| Arc::ptr_eq(&e.marker, &identity.marker))
        {
            Ok(())
        } else {
            Err(Error::Unavailable)
        }
    }

    pub fn new(tenant: &str) -> Result<Self> {
        if tenant.trim().is_empty() {
            return Err(Error::Config("empty tenant".into()));
        }
        Ok(Self(Arc::new(State {
            tenant: tenant.into(),
            senders: Mutex::new(HashMap::new()),
            sessions: Mutex::default(),
            next: AtomicU64::new(1),
        })))
    }
    pub fn bind(&self, name: &str, capacity: usize) -> Result<Mailbox> {
        if !(1..=65_536).contains(&capacity) || name.trim().is_empty() {
            return Err(Error::Config("invalid mailbox".into()));
        }
        let mut senders = self.0.senders.lock().map_err(|_| Error::Unavailable)?;
        if senders.contains_key(name) {
            return Err(Error::Config("duplicate address".into()));
        }
        let (tx, rx) = mpsc::channel(capacity);
        let marker = Arc::new(());
        senders.insert(
            name.into(),
            Endpoint {
                tx,
                marker: marker.clone(),
            },
        );
        Ok(Mailbox {
            name: name.into(),
            router: self.clone(),
            rx,
            marker,
        })
    }
}
impl Mailbox {
    pub fn send(&self, to: &str, body: impl Into<String>) -> Result<u64> {
        self.deliver(to, body.into(), None, None)
    }
    /// The same absolute deadline applies to the request and its single response.
    pub fn send_with_ttl(&self, to: &str, body: impl Into<String>, ttl: Duration) -> Result<u64> {
        if ttl.is_zero() {
            return Err(Error::InvalidInput);
        }
        let expires = Instant::now().checked_add(ttl).ok_or(Error::InvalidInput)?;
        self.deliver(to, body.into(), None, Some(expires))
    }
    pub fn reply(&self, request: &Message, body: impl Into<String>) -> Result<u64> {
        if request.to != self.name
            || request.tenant != self.router.0.tenant
            || request.route.request != Some(request.id)
            || request.correlation_id.is_some()
            || !Arc::ptr_eq(&self.marker, &request.route.destination)
        {
            return Err(Error::Denied);
        }
        if let Some(slot) = &request.route.direct {
            return slot.reply(self, request, body.into());
        }
        if request.route.replied.load(Ordering::Relaxed) {
            return Err(Error::Conflict);
        }
        self.deliver(
            &request.from,
            body.into(),
            Some(request),
            request.route.expires,
        )
    }
    fn deliver(
        &self,
        to: &str,
        body: String,
        request: Option<&Message>,
        expires: Option<Instant>,
    ) -> Result<u64> {
        if body.len() > MAX_MESSAGE_BYTES {
            return Err(Error::InvalidInput);
        }
        if expires.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(Error::Timeout);
        }
        let state = &self.router.0;
        let target = state
            .senders
            .lock()
            .map_err(|_| Error::Unavailable)?
            .get(to)
            .cloned()
            .ok_or(Error::Unavailable)?;
        if request.is_some_and(|msg| !Arc::ptr_eq(&msg.route.source, &target.marker)) {
            return Err(Error::Unavailable);
        }
        let permit = target.tx.try_reserve().map_err(|e| match e {
            mpsc::error::TrySendError::Closed(_) => Error::Unavailable,
            mpsc::error::TrySendError::Full(_) => Error::Full,
        })?;
        let id = self.router.issue()?;
        if expires.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(Error::Timeout);
        }
        // Claim only after reserving space. Backpressure permits a later retry.
        if request.is_some_and(|msg| msg.route.replied.swap(true, Ordering::Relaxed)) {
            return Err(Error::Conflict);
        }
        permit.send(Message {
            id,
            tenant: state.tenant.clone(),
            from: self.name.clone(),
            to: to.into(),
            correlation_id: request.map(|msg| msg.id),
            body,
            route: Route {
                source: self.marker.clone(),
                destination: target.marker,
                request: request.is_none().then_some(id),
                replied: AtomicBool::new(false),
                direct: None,
                expires,
            },
        });
        Ok(id)
    }
    /// Discard expired or cancelled queue entries. Use a caller-side timeout to bound the receive wait.
    pub async fn recv(&mut self) -> Option<Message> {
        while let Some(message) = self.rx.recv().await {
            if let Some(slot) = &message.route.direct
                && self.router.live(&slot.source).is_err()
            {
                continue;
            }
            if !message.is_expired() && !message.is_cancelled() {
                return Some(message);
            }
        }
        None
    }
}
impl Drop for Mailbox {
    fn drop(&mut self) {
        if let Ok(mut senders) = self.router.0.senders.lock() {
            senders.remove(&self.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn request_reply_and_backpressure() -> Result<()> {
        let router = LocalRouter::new("org")?;
        let mut a = router.bind("a", 1)?;
        let mut b = router.bind("b", 1)?;
        let id = a.send("b", "query")?;
        assert_eq!(a.send("b", "overflow"), Err(Error::Full));
        let request = b.recv().await.unwrap();
        assert_eq!(request.from, "a");
        b.reply(&request, "done")?;
        assert_eq!(a.recv().await.unwrap().correlation_id, Some(id));
        drop(b);
        assert_eq!(a.send("b", "late"), Err(Error::Unavailable));
        let _b = router.bind("b", 1)?;
        Ok(())
    }
    #[test]
    fn rejects_cross_tenant_and_duplicate_binding() -> Result<()> {
        let x = LocalRouter::new("x")?;
        let a = x.bind("a", 1)?;
        assert!(x.bind("a", 1).is_err());
        let _b = LocalRouter::new("y")?.bind("b", 1)?;
        assert_eq!(a.send("b", "private"), Err(Error::Unavailable));
        Ok(())
    }
}

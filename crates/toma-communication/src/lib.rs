//! In-process transport. Only trusted host code creates tenant routers and binds addresses.
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::mpsc::{self, Receiver, Sender};
use toma_core::{Error, Result};

#[derive(Debug, PartialEq, Eq)]
pub struct Message {
    pub id: u64,
    pub tenant: String,
    pub from: String,
    pub to: String,
    pub correlation_id: Option<u64>,
    pub body: String,
}
struct State {
    tenant: String,
    senders: Mutex<HashMap<String, Sender<Message>>>,
    next: AtomicU64,
}
#[derive(Clone)]
pub struct LocalRouter(Arc<State>);
pub struct Mailbox {
    name: String,
    router: LocalRouter,
    rx: Receiver<Message>,
}

impl LocalRouter {
    pub fn new(tenant: &str) -> Result<Self> {
        if tenant.trim().is_empty() {
            return Err(Error::Config("empty tenant".into()));
        }
        Ok(Self(Arc::new(State {
            tenant: tenant.into(),
            senders: Mutex::new(HashMap::new()),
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
        senders.insert(name.into(), tx);
        Ok(Mailbox {
            name: name.into(),
            router: self.clone(),
            rx,
        })
    }
}
impl Mailbox {
    pub fn send(&self, to: &str, body: impl Into<String>) -> Result<u64> {
        self.deliver(to, body.into(), None)
    }
    pub fn reply(&self, request: &Message, body: impl Into<String>) -> Result<u64> {
        if request.to != self.name || request.tenant != self.router.0.tenant {
            return Err(Error::Denied);
        }
        self.deliver(&request.from, body.into(), Some(request.id))
    }
    fn deliver(&self, to: &str, body: String, correlation_id: Option<u64>) -> Result<u64> {
        if body.len() > 65_536 {
            return Err(Error::InvalidInput);
        }
        let state = &self.router.0;
        let tx = state
            .senders
            .lock()
            .map_err(|_| Error::Unavailable)?
            .get(to)
            .cloned()
            .ok_or(Error::Unavailable)?;
        let id = state.next.fetch_add(1, Ordering::Relaxed);
        tx.try_send(Message {
            id,
            tenant: state.tenant.clone(),
            from: self.name.clone(),
            to: to.into(),
            correlation_id,
            body,
        })
        .map_err(|e| match e {
            mpsc::error::TrySendError::Closed(_) => Error::Unavailable,
            mpsc::error::TrySendError::Full(_) => Error::Full,
        })?;
        Ok(id)
    }
    pub async fn recv(&mut self) -> Option<Message> {
        self.rx.recv().await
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

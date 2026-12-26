//! Bounded live fan-out. A topic is a host-created capability, not a global name.
use super::{Identity, LocalRouter, Mailbox};
use std::{sync::Arc, time::Duration};
use tokio::{sync::broadcast, time::Instant};
use toma_core::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopicAction {
    Publish,
    Subscribe,
}

type Authorize = dyn Fn(&str, &str, &str, TopicAction) -> bool + Send + Sync;

pub struct LocalTopic {
    router: LocalRouter,
    name: String,
    authorize: Box<Authorize>,
    sender: broadcast::Sender<Arc<Envelope>>,
}

struct Envelope {
    id: u64,
    source: Identity,
    body: Arc<str>,
    deadline: Instant,
}

pub struct Publication {
    pub id: u64,
    pub topic: String,
    pub publisher: String,
    pub body: Arc<str>,
}

pub struct Subscription<'a> {
    topic: &'a LocalTopic,
    actor: &'a Mailbox,
    rx: Option<broadcast::Receiver<Arc<Envelope>>>,
}

impl LocalRouter {
    /// Share the returned handle. Two separately created topics are independent,
    /// even if their display names match. Authorize (tenant, topic, mailbox, action).
    pub fn topic(
        &self,
        name: &str,
        capacity: usize,
        authorize: impl Fn(&str, &str, &str, TopicAction) -> bool + Send + Sync + 'static,
    ) -> Result<LocalTopic> {
        if name.trim().is_empty()
            || name.len() > 256
            || name.chars().any(char::is_control)
            || !(1..=4096).contains(&capacity)
            || !capacity.is_power_of_two()
        {
            return Err(Error::InvalidInput);
        }
        Ok(LocalTopic {
            router: self.clone(),
            name: name.to_owned(),
            authorize: Box::new(authorize),
            sender: broadcast::channel(capacity).0,
        })
    }
}

impl LocalTopic {
    fn check(&self, name: &str, action: TopicAction) -> Result<()> {
        if (self.authorize)(&self.router.0.tenant, &self.name, name, action) {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }

    pub fn subscribe<'a>(&'a self, actor: &'a Mailbox) -> Result<Subscription<'a>> {
        self.router.identify(actor)?;
        self.check(&actor.name, TopicAction::Subscribe)?;
        Ok(Subscription {
            topic: self,
            actor,
            rx: Some(self.sender.subscribe()),
        })
    }

    /// The ID acknowledges enqueue only. No active receivers means Unavailable.
    pub fn publish(&self, actor: &Mailbox, body: &str, ttl: Duration) -> Result<u64> {
        if ttl.is_zero() || body.len() > 65_536 {
            return Err(Error::InvalidInput);
        }
        let deadline = Instant::now().checked_add(ttl).ok_or(Error::InvalidInput)?;
        let source = self.router.identify(actor)?;
        self.check(&source.name, TopicAction::Publish)?;
        let id = self.router.issue()?;
        if Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        self.sender
            .send(Arc::new(Envelope {
                id,
                source,
                body: body.into(),
                deadline,
            }))
            .map_err(|_| Error::Unavailable)?;
        Ok(id)
    }
}

impl Subscription<'_> {
    fn check(&mut self) -> Result<()> {
        if self.rx.is_none() {
            return Err(Error::Unavailable);
        }
        if let Err(err) = self.topic.check(&self.actor.name, TopicAction::Subscribe) {
            // A revoked receiver cannot later resume its old backlog.
            self.rx = None;
            return Err(err);
        }
        Ok(())
    }

    /// Lag is explicit (Full). Expired, stale or denied publications are
    /// consumed without revealing the payload. Drop the subscription to leave.
    pub async fn recv(&mut self) -> Result<Publication> {
        self.check()?;
        let item = self.rx.as_mut().ok_or(Error::Unavailable)?.recv().await;
        self.check()?;
        let message = item.map_err(|err| match err {
            broadcast::error::RecvError::Lagged(_) => Error::Full,
            broadcast::error::RecvError::Closed => Error::Unavailable,
        })?;
        self.topic
            .check(&message.source.name, TopicAction::Publish)?;
        self.check()?;
        self.topic.router.live(&message.source)?;
        if Instant::now() >= message.deadline {
            return Err(Error::Timeout);
        }
        Ok(Publication {
            id: message.id,
            topic: self.topic.name.clone(),
            publisher: message.source.name.clone(),
            body: message.body.clone(),
        })
    }
}

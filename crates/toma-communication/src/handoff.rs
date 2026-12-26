//! Exclusive local session ownership. Application data never flows through offers.
use super::{Identity, LocalRouter, Mailbox};
use std::{
    sync::{Mutex, MutexGuard},
    time::Duration,
};
use tokio::time::Instant;
use toma_core::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionAction<'a> {
    Handle,
    OfferTo(&'a str),
    AcceptFrom(&'a str),
}

type Authorize = dyn Fn(&str, &str, &str, SessionAction<'_>) -> bool + Send + Sync;

struct Offer {
    id: u64,
    target: Identity,
    deadline: Instant,
}

struct Ownership {
    current: Identity,
    pending: Option<Offer>,
    busy: bool,
}

pub struct LocalSession {
    router: LocalRouter,
    name: String,
    authorize: Box<Authorize>,
    state: Mutex<Ownership>,
}

impl LocalRouter {
    /// The host authorizes (tenant, session, mailbox, action). A session name
    /// is unique among live sessions on this router. Dropping it closes it.
    pub fn open_session(
        &self,
        name: &str,
        owner: &Mailbox,
        authorize: impl Fn(&str, &str, &str, SessionAction<'_>) -> bool + Send + Sync + 'static,
    ) -> Result<LocalSession> {
        if name.trim().is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
            return Err(Error::InvalidInput);
        }
        let current = self.identify(owner)?;
        if !authorize(&self.0.tenant, name, &current.name, SessionAction::Handle) {
            return Err(Error::Denied);
        }
        let mut sessions = self.0.sessions.lock().map_err(|_| Error::Unavailable)?;
        if !sessions.insert(name.to_owned()) {
            return Err(Error::Conflict);
        }
        Ok(LocalSession {
            router: self.clone(),
            name: name.to_owned(),
            authorize: Box::new(authorize),
            state: Mutex::new(Ownership {
                current,
                pending: None,
                busy: false,
            }),
        })
    }
}

impl Drop for LocalSession {
    fn drop(&mut self) {
        if let Ok(mut sessions) = self.router.0.sessions.lock() {
            sessions.remove(&self.name);
        }
    }
}

impl LocalSession {
    fn check(&self, who: &Identity, action: SessionAction<'_>) -> Result<()> {
        if (self.authorize)(&self.router.0.tenant, &self.name, &who.name, action) {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }
    fn state(&self) -> Result<MutexGuard<'_, Ownership>> {
        self.state.lock().map_err(|_| Error::Unavailable)
    }

    fn owner(&self, endpoint: &Mailbox) -> Result<Identity> {
        let state = self.state()?;
        if !state.current.matches(endpoint) {
            return Err(Error::Denied);
        }
        Ok(state.current.clone())
    }

    /// Keep this guard alive for the entire turn, including output acceptance.
    pub fn begin<'a>(&'a self, actor: &'a Mailbox) -> Result<SessionTurn<'a>> {
        let owner = self.owner(actor)?;
        self.check(&owner, SessionAction::Handle)?;
        let mut state = self.state()?;
        if !state.current.matches(actor) {
            return Err(Error::Denied);
        }
        if state.busy {
            return Err(Error::Conflict);
        }
        state.busy = true;
        Ok(SessionTurn {
            session: self,
            actor,
        })
    }

    /// The original endpoint retains ownership until the recipient accepts.
    pub fn offer(&self, from: &Mailbox, to: &Mailbox, ttl: Duration) -> Result<u64> {
        if ttl.is_zero() {
            return Err(Error::InvalidInput);
        }
        let deadline = Instant::now().checked_add(ttl).ok_or(Error::InvalidInput)?;
        let owner = self.owner(from)?;
        let target = self.router.identify(to)?;
        if target.matches(from) {
            return Err(Error::Denied);
        }
        self.check(&owner, SessionAction::Handle)?;
        self.check(&owner, SessionAction::OfferTo(&target.name))?;
        let mut state = self.state()?;
        if !state.current.matches(from) {
            return Err(Error::Denied);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(Error::Timeout);
        }
        if state.busy
            || state
                .pending
                .as_ref()
                .is_some_and(|offer| now < offer.deadline)
        {
            return Err(Error::Conflict);
        }
        let id = self.router.issue()?;
        state.pending = Some(Offer {
            id,
            target,
            deadline,
        });
        Ok(id)
    }

    /// Both parties' authorizations must still hold at confirmation. No
    /// application callback runs under the ownership or address lock.
    pub fn accept(&self, to: &Mailbox, id: u64) -> Result<()> {
        let (source, target) = {
            let state = self.state()?;
            let offer = state
                .pending
                .as_ref()
                .filter(|o| o.id == id)
                .ok_or(Error::Conflict)?;
            if !offer.target.matches(to) {
                return Err(Error::Denied);
            }
            (state.current.clone(), offer.target.clone())
        };
        self.check(&source, SessionAction::Handle)?;
        self.check(&source, SessionAction::OfferTo(&target.name))?;
        self.check(&target, SessionAction::AcceptFrom(&source.name))?;
        self.check(&target, SessionAction::Handle)?;
        let mut state = self.state()?;
        let offer = state
            .pending
            .as_ref()
            .filter(|o| o.id == id)
            .ok_or(Error::Conflict)?;
        if state.busy {
            return Err(Error::Conflict);
        }
        self.router.live(&source)?;
        if Instant::now() >= offer.deadline {
            return Err(Error::Timeout);
        }
        state.current = target;
        state.pending = None;
        Ok(())
    }

    /// Either original party can withdraw or decline without receiving data.
    pub fn cancel_offer(&self, endpoint: &Mailbox, id: u64) -> Result<()> {
        let mut state = self.state()?;
        let offer = state
            .pending
            .as_ref()
            .filter(|o| o.id == id)
            .ok_or(Error::Conflict)?;
        if !state.current.matches(endpoint) && !offer.target.matches(endpoint) {
            return Err(Error::Denied);
        }
        state.pending = None;
        Ok(())
    }
}

#[must_use = "keep the guard until the session turn has ended"]
pub struct SessionTurn<'a> {
    session: &'a LocalSession,
    actor: &'a Mailbox,
}
impl SessionTurn<'_> {
    /// Recheck before returning work to the caller. Runtime policies still apply.
    pub fn check(&self) -> Result<()> {
        self.session
            .check(&self.session.owner(self.actor)?, SessionAction::Handle)
    }
}
impl Drop for SessionTurn<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.session.state.lock() {
            state.busy = false;
        }
    }
}

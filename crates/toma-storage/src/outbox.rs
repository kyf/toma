//! Host-originated events for one provisioned (possibly offline) instance.
//! A transfer updates the outgoing ledger and the existing inbox together.
use crate::{
    InstanceCommand, InstanceKey, InstancePhase, InstanceState, InstanceStore,
    MAX_CHECKPOINT_BYTES, MAX_EVENT_BYTES, MAX_EVENT_IDS, TemplateId, valid,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    time::{SystemTime, UNIX_EPOCH},
};
use toma_core::{Error, Result};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum OutboxStatus {
    Pending,
    /// The revision at which the recipient accepted the message. This is
    /// neither a model result nor proof of successful business processing.
    Enqueued {
        revision: u64,
    },
    Withdrawn,
    Expired,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    expires_at_ms: u64,
    input: Option<String>,
    status: OutboxStatus,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u8,
    key: String,
    template: TemplateId,
    revision: u64,
    entries: Vec<Entry>,
}

#[derive(Clone)]
pub struct OutboxState(Record);

enum Action {
    Stage { input: String, expires_at_ms: u64 },
    Transfer,
    Withdraw,
}

/// Recheck live permissions after acquiring both write locks. This callback
/// must be fast and must not re-enter the store.
pub type OutboxGuard = Box<dyn FnOnce(&toma_core::Scope) -> bool + Send>;

/// Commands bind the authenticated recipient and its pinned template, not
/// its changing inbox revision. Transfers use the current revision under lock.
pub struct OutboxCommand {
    key: String,
    template: TemplateId,
    id: String,
    action: Action,
    guard: OutboxGuard,
}

impl OutboxCommand {
    fn new(
        key: &InstanceKey,
        recipient: &InstanceState,
        id: &str,
        action: Action,
        guard: OutboxGuard,
    ) -> Result<Self> {
        if !recipient.belongs_to(key)? {
            return Err(Error::Denied);
        }
        if !valid(id) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            key: key.encoded()?,
            template: TemplateId::new(recipient.name(), recipient.version())?,
            id: id.into(),
            action,
            guard,
        })
    }

    pub fn stage(
        key: &InstanceKey,
        recipient: &InstanceState,
        id: &str,
        input: &str,
        expires_at_ms: u64,
        guard: OutboxGuard,
    ) -> Result<Self> {
        if input.len() > MAX_EVENT_BYTES || input.trim().is_empty() {
            return Err(Error::InvalidInput);
        }
        Self::new(
            key,
            recipient,
            id,
            Action::Stage {
                input: input.into(),
                expires_at_ms,
            },
            guard,
        )
    }

    pub fn transfer(
        key: &InstanceKey,
        recipient: &InstanceState,
        id: &str,
        guard: OutboxGuard,
    ) -> Result<Self> {
        Self::new(key, recipient, id, Action::Transfer, guard)
    }

    pub fn withdraw(
        key: &InstanceKey,
        recipient: &InstanceState,
        id: &str,
        guard: OutboxGuard,
    ) -> Result<Self> {
        Self::new(key, recipient, id, Action::Withdraw, guard)
    }
}

fn now_ms() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Timeout)?
        .as_millis()
        .try_into()
        .map_err(|_| Error::Timeout)
}

impl OutboxState {
    pub fn belongs_to(&self, key: &InstanceKey, recipient: &InstanceState) -> Result<bool> {
        if !recipient.belongs_to(key)?
            || self.0.key != key.encoded()?
            || self.0.template.name != recipient.name()
            || self.0.template.version != recipient.version()
        {
            return Ok(false);
        }
        let mut admissions = std::collections::HashMap::new();
        for entry in &self.0.entries {
            if entry.expires_at_ms > recipient.expires_at_ms() {
                return Ok(false);
            }
            if let OutboxStatus::Enqueued { revision } = entry.status {
                admissions.insert(entry.id.as_str(), revision);
            }
        }
        Ok(recipient.matches_admissions(admissions))
    }

    /// Revision of the entire ledger, distinct from an inbox admission receipt.
    /// Every mutation increments it. A terminal replay leaves it unchanged.
    pub fn revision(&self) -> u64 {
        self.0.revision
    }

    pub fn status(&self, id: &str) -> Option<OutboxStatus> {
        self.0.entries.iter().find(|e| e.id == id).map(|e| e.status)
    }

    /// Verify an exact staging receipt without exposing a stored message body.
    /// The deadline is the effective one after applying the recipient's limit.
    pub fn matches_pending(&self, id: &str, input: &str, expires_at_ms: u64) -> bool {
        self.0.entries.iter().any(|entry| {
            entry.id == id
                && entry.status == OutboxStatus::Pending
                && entry.expires_at_ms == expires_at_ms
                && entry.input.as_deref() == Some(input)
        })
    }

    /// IDs and absolute admission deadlines in staging order. No payloads.
    pub fn pending(&self) -> impl Iterator<Item = (&str, u64)> {
        self.0
            .entries
            .iter()
            .filter(|e| e.status == OutboxStatus::Pending)
            .map(|e| (e.id.as_str(), e.expires_at_ms))
    }

    /// Must run on private copies while both the inbox and outbox are locked.
    pub fn advance(
        key: &InstanceKey,
        current: Option<Self>,
        recipient: &InstanceState,
        change: OutboxCommand,
    ) -> Result<(Self, Option<InstanceState>)> {
        let OutboxCommand {
            key: binding,
            template,
            id,
            action,
            guard,
        } = change;
        if !recipient.belongs_to(key)?
            || binding != key.encoded()?
            || template.name != recipient.name()
            || template.version != recipient.version()
        {
            return Err(Error::Denied);
        }
        let mut state = current.unwrap_or_else(|| {
            Self(Record {
                format: 1,
                key: binding,
                template,
                revision: 0,
                entries: Vec::new(),
            })
        });
        if !state.belongs_to(key, recipient)? {
            return Err(Error::Storage);
        }
        if !guard(key.scope()) {
            return Err(Error::Denied);
        }
        let mut inbox = None;
        match action {
            Action::Stage {
                input,
                expires_at_ms,
            } => {
                if state.status(&id).is_some() || recipient.delivery_status(&id).is_some() {
                    return Err(Error::Conflict);
                }
                if recipient.phase() == InstancePhase::Closed {
                    return Err(Error::InvalidTransition);
                }
                if recipient.remaining() == 0 {
                    return Err(Error::StepLimit);
                }
                let expires_at_ms = expires_at_ms.min(recipient.expires_at_ms());
                if now_ms()? >= expires_at_ms {
                    return Err(Error::Timeout);
                }
                if state.0.entries.len() >= MAX_EVENT_IDS {
                    return Err(Error::Full);
                }
                state.0.entries.push(Entry {
                    id,
                    expires_at_ms,
                    input: Some(input),
                    status: OutboxStatus::Pending,
                });
            }
            Action::Transfer | Action::Withdraw => {
                let entry = state
                    .0
                    .entries
                    .iter_mut()
                    .find(|e| e.id == id)
                    .ok_or(Error::Denied)?;
                if entry.status != OutboxStatus::Pending {
                    if matches!(action, Action::Withdraw) && entry.status != OutboxStatus::Withdrawn
                    {
                        return Err(Error::Conflict);
                    }
                    // Repeating a transfer returns the original receipt even
                    // after the event was processed. No new inbox mutation.
                    return Ok((state, None));
                }
                let input = entry.input.take().ok_or(Error::Storage)?;
                entry.status = if matches!(action, Action::Withdraw) {
                    OutboxStatus::Withdrawn
                } else if now_ms()? >= entry.expires_at_ms.min(recipient.expires_at_ms()) {
                    OutboxStatus::Expired
                } else {
                    let queued = InstanceState::advance(
                        key,
                        Some(recipient),
                        recipient.revision(),
                        InstanceCommand::Enqueue { id, input },
                    )?;
                    let revision = queued.revision();
                    inbox = Some(queued);
                    OutboxStatus::Enqueued { revision }
                };
            }
        }
        state.0.revision += 1;
        Ok((state, inbox))
    }

    /// Contains live event bodies. Keep the encoded record private.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(&self.0).map_err(|_| Error::Storage)?;
        // Reserve room for the longest receipt and revision counter growth.
        if bytes.len() + 64 * self.pending().count() > MAX_CHECKPOINT_BYTES {
            return Err(Error::Full);
        }
        Ok(bytes)
    }

    pub fn decode(key: &InstanceKey, bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(Error::Storage);
        }
        let record: Record = serde_json::from_slice(bytes).map_err(|_| Error::Storage)?;
        record.template.validate().map_err(|_| Error::Storage)?;
        if record.key != key.encoded()?
            || record.format != 1
            || !(1..=MAX_EVENT_IDS).contains(&record.entries.len())
        {
            return Err(Error::Storage);
        }
        let mut ids = HashSet::new();
        let mut revisions = HashSet::new();
        let mut expected = record.entries.len() as u64;
        for entry in &record.entries {
            if !valid(&entry.id) || !ids.insert(&entry.id) || entry.expires_at_ms == 0 {
                return Err(Error::Storage);
            }
            match (&entry.input, entry.status) {
                (Some(body), OutboxStatus::Pending)
                    if !body.trim().is_empty() && body.len() <= MAX_EVENT_BYTES => {}
                (None, OutboxStatus::Enqueued { revision })
                    if revision >= 2 && revisions.insert(revision) =>
                {
                    expected += 1
                }
                (None, OutboxStatus::Expired | OutboxStatus::Withdrawn) => expected += 1,
                _ => return Err(Error::Storage),
            }
        }
        if record.revision != expected {
            return Err(Error::Storage);
        }
        let state = Self(record);
        state.encode().map_err(|_| Error::Storage)?;
        Ok(state)
    }
}

/// Implementations must persist the two outputs of advance in one transaction
/// or neither. Check authorization even on replay. When the ledger revision
/// is unchanged, return the existing receipt without rewriting either record.
/// Never route across stores, even if the instance keys match.
#[async_trait]
pub trait OutboxStore: InstanceStore {
    async fn load_outbox(&self, key: &InstanceKey) -> Result<Option<OutboxState>>;
    async fn change_outbox(&self, key: &InstanceKey, change: OutboxCommand) -> Result<OutboxState>;
}

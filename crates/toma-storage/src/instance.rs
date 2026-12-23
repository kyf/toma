//! Versioned root-instance snapshots between successful exchanges.
use super::{MAX_CHECKPOINT_BYTES, valid};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use toma_core::{Error, Result, Scope};

/// A durable, host-assigned ID scoped to one trusted tenant, subject and session.
#[derive(Clone, Hash, PartialEq, Eq)]
pub struct InstanceKey {
    scope: Scope,
    id: String,
}
impl InstanceKey {
    pub fn new(scope: Scope, id: &str) -> Result<Self> {
        if ![&scope.tenant, &scope.subject, &scope.session, id]
            .into_iter()
            .all(valid)
        {
            return Err(Error::Config("invalid instance key".into()));
        }
        Ok(Self {
            scope,
            id: id.into(),
        })
    }
    pub fn scope(&self) -> &Scope {
        &self.scope
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn encoded(&self) -> Result<String> {
        serde_json::to_string(&[
            &self.scope.tenant,
            &self.scope.subject,
            &self.scope.session,
            &self.id,
        ])
        .map_err(|_| Error::Storage)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstancePhase {
    Sleeping,
    Processing,
    Closed,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Exchange {
    pub user: String,
    pub answer: Value,
}

pub enum InstanceCommand {
    Create {
        name: String,
        version: String,
        expires_at_ms: u64,
        steps: u32,
        max_pairs: usize,
    },
    Claim,
    Park {
        remaining: u32,
        max_pairs: usize,
        exchange: Option<Exchange>,
    },
    Close,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u8,
    key: String,
    name: String,
    version: String,
    expires_at_ms: u64,
    max_pairs: usize,
    remaining: u32,
    revision: u64,
    phase: InstancePhase,
    history: Vec<Exchange>,
}

#[derive(Clone)]
pub struct InstanceState(Record);

impl std::fmt::Debug for InstanceState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstanceState")
            .field("revision", &self.revision())
            .field("phase", &self.phase())
            .field("remaining", &self.remaining())
            .finish_non_exhaustive()
    }
}

impl InstanceState {
    pub fn revision(&self) -> u64 {
        self.0.revision
    }
    pub fn phase(&self) -> InstancePhase {
        self.0.phase
    }
    pub fn name(&self) -> &str {
        &self.0.name
    }
    pub fn version(&self) -> &str {
        &self.0.version
    }
    pub fn expires_at_ms(&self) -> u64 {
        self.0.expires_at_ms
    }
    pub fn remaining(&self) -> u32 {
        self.0.remaining
    }
    pub fn max_pairs(&self) -> usize {
        self.0.max_pairs
    }
    pub fn history(&self) -> &[Exchange] {
        &self.0.history
    }
    pub fn belongs_to(&self, key: &InstanceKey) -> Result<bool> {
        Ok(self.0.key == key.encoded()?)
    }

    pub fn advance(
        key: &InstanceKey,
        current: Option<&Self>,
        expected: u64,
        change: InstanceCommand,
    ) -> Result<Self> {
        if current.map_or(0, Self::revision) != expected {
            return Err(Error::Conflict);
        }
        if let Some(old) = current
            && !old.belongs_to(key)?
        {
            return Err(Error::Storage);
        }
        let revision = expected.checked_add(1).ok_or(Error::Storage)?;
        let record = match (current, change) {
            (
                None,
                InstanceCommand::Create {
                    name,
                    version,
                    expires_at_ms,
                    steps,
                    max_pairs,
                },
            ) if valid(&name)
                && valid(&version)
                && expires_at_ms > 0
                && steps > 0
                && (1..=1024).contains(&max_pairs) =>
            {
                Record {
                    format: 1,
                    key: key.encoded()?,
                    name,
                    version,
                    expires_at_ms,
                    max_pairs,
                    remaining: steps,
                    revision,
                    phase: InstancePhase::Sleeping,
                    history: Vec::new(),
                }
            }
            (Some(old), InstanceCommand::Claim)
                if old.phase() == InstancePhase::Sleeping && old.remaining() > 0 =>
            {
                Record {
                    revision,
                    phase: InstancePhase::Processing,
                    ..old.0.clone()
                }
            }
            (
                Some(old),
                InstanceCommand::Park {
                    remaining,
                    max_pairs,
                    exchange,
                },
            ) if old.phase() == InstancePhase::Processing
                && remaining <= old.remaining()
                && (1..=old.max_pairs()).contains(&max_pairs)
                && (exchange.is_none() || remaining < old.remaining()) =>
            {
                let mut record = Record {
                    revision,
                    phase: InstancePhase::Sleeping,
                    remaining,
                    max_pairs,
                    ..old.0.clone()
                };
                if let Some(exchange) = exchange {
                    record.history.push(exchange);
                }
                record
                    .history
                    .drain(..record.history.len().saturating_sub(max_pairs));
                record
            }
            (Some(old), InstanceCommand::Close) if old.phase() == InstancePhase::Sleeping => {
                Record {
                    revision,
                    phase: InstancePhase::Closed,
                    remaining: 0,
                    history: Vec::new(),
                    ..old.0.clone()
                }
            }
            _ => return Err(Error::InvalidTransition),
        };
        let next = Self(record);
        let bytes = next.encode()?;
        // Leave space for larger revisions and the longer Processing phase.
        if next.phase() == InstancePhase::Sleeping && bytes.len() > MAX_CHECKPOINT_BYTES - 64 {
            return Err(Error::ContextLimit);
        }
        if Self::decode(key, &bytes)
            .map_err(|_| Error::InvalidInput)?
            .0
            != next.0
        {
            return Err(Error::InvalidInput);
        }
        Ok(next)
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(&self.0).map_err(|_| Error::Storage)?;
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(Error::ContextLimit);
        }
        Ok(bytes)
    }
    pub fn decode(key: &InstanceKey, bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(Error::Storage);
        }
        let r: Record = serde_json::from_slice(bytes).map_err(|_| Error::Storage)?;
        if r.format != 1
            || r.key != key.encoded()?
            || r.revision == 0
            || !valid(&r.name)
            || !valid(&r.version)
            || r.expires_at_ms == 0
            || !(1..=1024).contains(&r.max_pairs)
            || r.history.len() > r.max_pairs
            || (r.phase == InstancePhase::Sleeping) == r.revision.is_multiple_of(2)
            || (r.phase == InstancePhase::Processing && r.remaining == 0)
            || (r.phase == InstancePhase::Closed && (r.remaining != 0 || !r.history.is_empty()))
        {
            return Err(Error::Storage);
        }
        Ok(Self(r))
    }
}

#[async_trait]
pub trait InstanceStore: Send + Sync {
    async fn load_instance(&self, key: &InstanceKey) -> Result<Option<InstanceState>>;
    async fn change_instance(
        &self,
        key: &InstanceKey,
        expected: u64,
        change: InstanceCommand,
    ) -> Result<InstanceState>;
}

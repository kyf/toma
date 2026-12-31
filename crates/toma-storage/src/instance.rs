//! Versioned root-instance snapshots with a single durable event slot.
use super::{MAX_CHECKPOINT_BYTES, valid};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use toma_core::{Error, Result, Scope, Turn, validate_tool_steps};

/// A durable, host-assigned ID scoped to one trusted tenant, subject and session.
#[derive(Clone, Hash, PartialEq, Eq)]
pub struct InstanceKey {
    scope: Scope,
    id: String,
}
impl InstanceKey {
    /// Validate the authenticated components shared by instance keys and wakeups.
    pub fn validate_scope(scope: &Scope) -> Result<()> {
        if ![scope.tenant.as_str(), &scope.subject, &scope.session]
            .into_iter()
            .all(valid)
        {
            return Err(Error::Config("invalid instance key".into()));
        }
        Ok(())
    }
    pub fn new(scope: Scope, id: &str) -> Result<Self> {
        Self::validate_scope(&scope)?;
        if !valid(id) {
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
    Queued,
    Processing,
    Closed,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Exchange {
    pub user: String,
    pub answer: Value,
}

/// The first inbox format retains all IDs and refuses new events at capacity.
pub const MAX_EVENT_IDS: usize = 1024;
pub const MAX_EVENT_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeliveryStatus {
    Queued,
    Processing,
    Completed,
    Failed,
    Withdrawn,
    /// A trusted reviewer closed an interrupted turn without asserting its outcome.
    Interrupted,
}

/// Sensitive audit metadata for an explicitly terminated, interrupted turn.
/// The evidence is an opaque reference to the host's own investigation.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterruptionReview {
    pub actor: String,
    pub evidence: String,
    pub reviewed_at_ms: u64,
    pub claimed_revision: u64,
    pub event_id: Option<String>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    id: String,
    input: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    id: String,
    status: DeliveryStatus,
}

#[derive(Clone)]
pub enum InstanceCommand {
    Create {
        name: String,
        version: String,
        expires_at_ms: u64,
        steps: u32,
        max_pairs: usize,
    },
    Enqueue {
        id: String,
        input: String,
    },
    ClaimEvent {
        id: String,
    },
    Claim,
    Park {
        remaining: u32,
        max_pairs: usize,
        exchange: Option<Exchange>,
    },
    /// Opt-in, successful delivery with correlated tool steps in the same CAS.
    ParkWithTools {
        remaining: u32,
        max_pairs: usize,
        exchange: Exchange,
        steps: Vec<Turn>,
    },
    Close,
    CloseInterrupted {
        actor: String,
        evidence: String,
        reviewed_at_ms: u64,
    },
}

fn valid_event(id: &str, input: &str) -> bool {
    valid(id) && input.len() <= MAX_EVENT_BYTES
}

impl InstanceCommand {
    /// Bound both fields before copying untrusted input into an owned command.
    pub fn enqueue(id: &str, input: &str) -> Result<Self> {
        if !valid_event(id, input) {
            return Err(Error::InvalidInput);
        }
        Ok(Self::Enqueue {
            id: id.into(),
            input: input.into(),
        })
    }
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
    // When present, this vector is aligned with the public exchanges, including empty entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tool_history: Vec<Vec<Turn>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<Pending>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    receipts: Vec<Receipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interruption: Option<InterruptionReview>,
}

impl Record {
    // A claim needs room for a longer phase name and a larger revision.
    fn encoded_limit(&self) -> usize {
        match self.phase {
            InstancePhase::Sleeping => MAX_CHECKPOINT_BYTES - 64,
            InstancePhase::Queued => MAX_CHECKPOINT_BYTES - 256,
            InstancePhase::Processing | InstancePhase::Closed => MAX_CHECKPOINT_BYTES,
        }
    }

    fn valid_review(&self) -> bool {
        let Some(review) = &self.interruption else {
            return self.format
                == if self.pending.is_none() && self.receipts.is_empty() {
                    1
                } else {
                    2
                };
        };
        let event_id = self
            .receipts
            .last()
            .filter(|r| r.status == DeliveryStatus::Interrupted)
            .map(|r| r.id.as_str());
        self.format == 3
            && self.phase == InstancePhase::Closed
            && review.claimed_revision.checked_add(1) == Some(self.revision)
            && review.reviewed_at_ms > 0
            && valid(&review.actor)
            && valid(&review.evidence)
            && review.event_id.as_deref() == event_id
    }

    // Remove enqueue transitions and an optional close directly from Processing.
    // Revision one is creation. Every finished turn then accounts for two steps.
    fn turn_revision(&self) -> Option<u64> {
        let count = self.receipts.len() + usize::from(self.pending.is_some());
        if count > MAX_EVENT_IDS {
            return None;
        }
        let extra = count as u64 + u64::from(self.interruption.is_some());
        self.revision.checked_sub(extra).filter(|&n| n > 0)
    }

    fn valid_inbox(&self) -> bool {
        let Some(base) = self.turn_revision() else {
            return false;
        };
        if !self.valid_review()
            || base.is_multiple_of(2)
                != matches!(
                    self.phase,
                    InstancePhase::Processing | InstancePhase::Closed
                )
        {
            return false;
        }
        let finished = (base - 1) / 2;
        let mut ids = std::collections::HashSet::new();
        let mut delivered = 0;
        let mut failed = 0;
        for (index, receipt) in self.receipts.iter().enumerate() {
            if !valid(&receipt.id) || !ids.insert(&receipt.id) {
                return false;
            }
            match receipt.status {
                DeliveryStatus::Completed => delivered += 1,
                DeliveryStatus::Failed => failed += 1,
                DeliveryStatus::Withdrawn
                    if self.phase == InstancePhase::Closed
                        && self.interruption.is_none()
                        && index + 1 == self.receipts.len() => {}
                DeliveryStatus::Interrupted
                    if self.interruption.is_some() && index + 1 == self.receipts.len() => {}
                _ => return false,
            }
        }
        if delivered + failed > finished
            || self.history.len() as u64 + failed > finished
            || (delivered > 0 && self.phase != InstancePhase::Closed && self.history.is_empty())
        {
            return false;
        }
        match &self.pending {
            Some(p) => {
                matches!(
                    self.phase,
                    InstancePhase::Queued | InstancePhase::Processing
                ) && self.remaining > 0
                    && valid_event(&p.id, &p.input)
                    && !ids.contains(&p.id)
            }
            None => self.phase != InstancePhase::Queued,
        }
    }
    fn acknowledge(&mut self, status: DeliveryStatus) {
        if let Some(pending) = self.pending.take() {
            self.receipts.push(Receipt {
                id: pending.id,
                status,
            });
        }
    }
}

#[derive(Clone, PartialEq)]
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
    /// Sensitive host-only payload. Never part of Debug, public answers or events.
    pub fn tool_steps(&self, index: usize) -> Option<&[Turn]> {
        self.0.history.get(index)?;
        Some(self.0.tool_history.get(index).map_or(&[], Vec::as_slice))
    }
    pub fn history(&self) -> &[Exchange] {
        &self.0.history
    }
    /// Only for an authorized host. Do not log the actor, event or evidence reference.
    pub fn interruption_review(&self) -> Option<&InterruptionReview> {
        self.0.interruption.as_ref()
    }
    /// Only for the authenticated host. The queued body is sensitive.
    pub fn pending_event(&self) -> Option<(&str, &str)> {
        self.0
            .pending
            .as_ref()
            .map(|p| (p.id.as_str(), p.input.as_str()))
    }
    pub fn delivery_status(&self, id: &str) -> Option<DeliveryStatus> {
        if self.0.pending.as_ref().is_some_and(|p| p.id == id) {
            return Some(if self.phase() == InstancePhase::Processing {
                DeliveryStatus::Processing
            } else {
                DeliveryStatus::Queued
            });
        }
        self.0
            .receipts
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.status)
    }
    pub fn belongs_to(&self, key: &InstanceKey) -> Result<bool> {
        Ok(self.0.key == key.encoded()?)
    }

    /// Verify all known admission revisions together in inbox order. Direct
    /// turns leave no event ID and direct enqueues need no outbox record.
    pub(crate) fn matches_admissions(
        &self,
        mut admissions: std::collections::HashMap<&str, u64>,
    ) -> bool {
        if admissions.is_empty() {
            return true;
        }
        let Some(base) = self.0.turn_revision() else {
            return false;
        };
        let finished = (base - 1) / 2;
        let settled = |status| matches!(status, DeliveryStatus::Completed | DeliveryStatus::Failed);
        let events = self.0.receipts.iter().filter(|r| settled(r.status)).count() as u64;
        let Some(direct) = finished.checked_sub(events) else {
            return false;
        };
        let receipts = self
            .0
            .receipts
            .iter()
            .map(|r| (r.id.as_str(), settled(r.status)));
        let pending = self.0.pending.iter().map(|p| (p.id.as_str(), false));
        let mut prior = 0;
        for (index, (id, done)) in receipts.chain(pending).enumerate() {
            let Some(at) = admissions.remove(id) else {
                continue;
            };
            // Create + enqueue, plus enqueue/claim/park for each earlier event.
            // All other increments before admission must be pairs of direct turns.
            let Some(extra) = at.checked_sub(2 + 3 * index as u64) else {
                return false;
            };
            let before = extra / 2;
            if !extra.is_multiple_of(2)
                || before < prior
                || before > direct
                || (!done && before != direct)
            {
                return false;
            }
            prior = before;
        }
        admissions.is_empty()
    }

    /// Check that taking the slot changed only the phase and revision.
    pub fn is_claim_of(&self, previous: &Self) -> bool {
        let (a, b) = (&self.0, &previous.0);
        a.phase == InstancePhase::Processing
            && matches!(b.phase, InstancePhase::Sleeping | InstancePhase::Queued)
            && Some(a.revision) == b.revision.checked_add(1)
            && a.format == b.format
            && a.key == b.key
            && a.name == b.name
            && a.version == b.version
            && a.expires_at_ms == b.expires_at_ms
            && a.remaining == b.remaining
            && a.max_pairs == b.max_pairs
            && a.history == b.history
            && a.tool_history == b.tool_history
            && a.pending == b.pending
            && a.receipts == b.receipts
            && a.interruption == b.interruption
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
        let (change, steps) = match change {
            InstanceCommand::ParkWithTools {
                remaining,
                max_pairs,
                exchange,
                steps,
            } => {
                if steps.is_empty() || validate_tool_steps(&steps).is_err() {
                    return Err(Error::InvalidInput);
                }
                (
                    InstanceCommand::Park {
                        remaining,
                        max_pairs,
                        exchange: Some(exchange),
                    },
                    steps,
                )
            }
            other => (other, vec![]),
        };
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
                    tool_history: Vec::new(),
                    pending: None,
                    receipts: Vec::new(),
                    interruption: None,
                }
            }
            (Some(old), InstanceCommand::Enqueue { id, input }) => {
                if !valid_event(&id, &input) {
                    return Err(Error::InvalidInput);
                }
                if old.delivery_status(&id).is_some() {
                    return Err(Error::Conflict);
                }
                if old.phase() == InstancePhase::Closed {
                    return Err(Error::InvalidTransition);
                }
                if old.remaining() == 0 {
                    return Err(Error::StepLimit);
                }
                if old.phase() != InstancePhase::Sleeping || old.0.receipts.len() >= MAX_EVENT_IDS {
                    return Err(Error::Full);
                }
                Record {
                    format: 2,
                    revision,
                    phase: InstancePhase::Queued,
                    pending: Some(Pending { id, input }),
                    ..old.0.clone()
                }
            }
            (Some(old), InstanceCommand::ClaimEvent { id })
                if old.phase() == InstancePhase::Queued
                    && old.delivery_status(&id) == Some(DeliveryStatus::Queued) =>
            {
                Record {
                    revision,
                    phase: InstancePhase::Processing,
                    ..old.0.clone()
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
                if let (Some(p), Some(pair)) = (&record.pending, &exchange)
                    && p.input != pair.user
                {
                    return Err(Error::InvalidTransition);
                }
                record.acknowledge(if exchange.is_some() {
                    DeliveryStatus::Completed
                } else {
                    DeliveryStatus::Failed
                });
                if let Some(exchange) = exchange {
                    if !steps.is_empty() || !record.tool_history.is_empty() {
                        record
                            .tool_history
                            .resize_with(record.history.len(), Vec::new);
                        record.tool_history.push(steps);
                    }
                    record.history.push(exchange);
                }
                let drop_count = record.history.len().saturating_sub(max_pairs);
                record.history.drain(..drop_count);
                if !record.tool_history.is_empty() {
                    record.tool_history.drain(..drop_count);
                    if record.tool_history.iter().all(Vec::is_empty) {
                        record.tool_history.clear();
                    }
                }
                record
                    .history
                    .drain(..record.history.len().saturating_sub(max_pairs));
                record
            }
            (Some(old), InstanceCommand::Close)
                if matches!(old.phase(), InstancePhase::Sleeping | InstancePhase::Queued) =>
            {
                let mut record = Record {
                    revision,
                    phase: InstancePhase::Closed,
                    remaining: 0,
                    history: Vec::new(),
                    tool_history: Vec::new(),
                    ..old.0.clone()
                };
                record.acknowledge(DeliveryStatus::Withdrawn);
                record
            }
            (
                Some(old),
                InstanceCommand::CloseInterrupted {
                    actor,
                    evidence,
                    reviewed_at_ms,
                },
            ) if old.phase() == InstancePhase::Processing => {
                if !valid(&actor) || !valid(&evidence) || reviewed_at_ms == 0 {
                    return Err(Error::InvalidInput);
                }
                let mut record = Record {
                    format: 3,
                    revision,
                    phase: InstancePhase::Closed,
                    remaining: 0,
                    history: Vec::new(),
                    tool_history: Vec::new(),
                    interruption: Some(InterruptionReview {
                        actor,
                        evidence,
                        reviewed_at_ms,
                        claimed_revision: expected,
                        event_id: old.0.pending.as_ref().map(|p| p.id.clone()),
                    }),
                    ..old.0.clone()
                };
                record.acknowledge(DeliveryStatus::Interrupted);
                record
            }
            _ => return Err(Error::InvalidTransition),
        };
        let next = Self(record);
        let bytes = next.encode()?;
        // Encoding already checked capacity. A claim inherits its predecessor's reserve.
        if Self::parse(key, &bytes).map_err(|_| Error::InvalidInput)? != next.0 {
            return Err(Error::InvalidInput);
        }
        Ok(next)
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(&self.0).map_err(|_| Error::Storage)?;
        if bytes.len() > self.0.encoded_limit() {
            return Err(Error::ContextLimit);
        }
        Ok(bytes)
    }
    pub fn decode(key: &InstanceKey, bytes: &[u8]) -> Result<Self> {
        let mut record = Self::parse(key, bytes)?;
        // Measure compact JSON. A claim changes only phase and revision, and
        // may legitimately consume reserve (e.g. revision 9 becomes 10).
        let phase = record.phase;
        let revision = record.revision;
        if phase == InstancePhase::Processing {
            record.phase = if record.pending.is_some() {
                InstancePhase::Queued
            } else {
                InstancePhase::Sleeping
            };
            record.revision = revision.checked_sub(1).ok_or(Error::Storage)?;
        }
        serde_json::to_writer(super::CheckpointSpace(record.encoded_limit()), &record)
            .map_err(|_| Error::Storage)?;
        record.phase = phase;
        record.revision = revision;
        Ok(Self(record))
    }

    fn parse(key: &InstanceKey, bytes: &[u8]) -> Result<Record> {
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(Error::Storage);
        }
        let r: Record = serde_json::from_slice(bytes).map_err(|_| Error::Storage)?;
        if !r.valid_inbox()
            || r.key != key.encoded()?
            || r.revision == 0
            || !valid(&r.name)
            || !valid(&r.version)
            || r.expires_at_ms == 0
            || !(1..=1024).contains(&r.max_pairs)
            || r.history.len() > r.max_pairs
            || (!r.tool_history.is_empty()
                && (r.tool_history.len() != r.history.len()
                    || r.tool_history.iter().all(Vec::is_empty)
                    || r.tool_history
                        .iter()
                        .any(|steps| validate_tool_steps(steps).is_err())))
            || (r.phase == InstancePhase::Processing && r.remaining == 0)
            || (r.phase == InstancePhase::Closed && (r.remaining != 0 || !r.history.is_empty()))
        {
            return Err(Error::Storage);
        }
        Ok(r)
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

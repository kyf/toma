//! Versioned checkpoints for one approval-gated external write.
//! Only trusted host code may use the low-level store. Use the Runtime for authorization.
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use toma_core::{Error, Result, Scope, ToolCall};

pub const MAX_CHECKPOINT_BYTES: usize = 1 << 20;
const MAX_SUBMISSION_BYTES: usize = MAX_CHECKPOINT_BYTES - 4096;

fn valid(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

/// Construct from an authenticated host scope. Never derive the scope from a model.
#[derive(Clone, Eq, PartialEq, Hash)]
pub struct RunKey {
    scope: Scope,
    instance: String,
    task: String,
    run: String,
}
impl RunKey {
    pub fn new(scope: Scope, instance: &str, task: &str, run: &str) -> Result<Self> {
        if ![
            &scope.tenant,
            &scope.subject,
            &scope.session,
            instance,
            task,
            run,
        ]
        .into_iter()
        .all(valid)
        {
            return Err(Error::Config("invalid durable run identity".into()));
        }
        Ok(Self {
            scope,
            instance: instance.into(),
            task: task.into(),
            run: run.into(),
        })
    }
    pub fn scope(&self) -> &Scope {
        &self.scope
    }
    pub fn instance(&self) -> &str {
        &self.instance
    }
    pub fn task(&self) -> &str {
        &self.task
    }
    pub fn run(&self) -> &str {
        &self.run
    }
    /// Unambiguous storage key. Contains sensitive identifiers, never log it.
    pub fn encoded(&self) -> Result<String> {
        serde_json::to_string(&[
            &self.scope.tenant,
            &self.scope.subject,
            &self.scope.session,
            &self.instance,
            &self.task,
            &self.run,
        ])
        .map_err(|_| Error::Storage)
    }
    /// A retry of the same task operation must keep this key across Run IDs.
    /// The external system must reject reuse with different semantics or arguments.
    pub fn operation_id(&self, call: &ToolCall) -> Result<String> {
        if !valid(&call.name) || !valid(&call.id) {
            return Err(Error::InvalidInput);
        }
        serde_json::to_string(&[
            &self.scope.tenant,
            &self.scope.subject,
            &self.instance,
            &self.task,
            &call.name,
            &call.id,
        ])
        .map_err(|_| Error::Storage)
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteIntent {
    pub agent: String,
    pub definition_version: String,
    pub tool_version: String,
    pub call: ToolCall,
    pub expires_at_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunPhase {
    WaitingApproval,
    Approved,
    Rejected,
    Cancelled,
    Expired,
    Reconciling,
    Completed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunChange {
    pub revision: u64,
    pub phase: RunPhase,
}

/// Persisted transitions contain private application data. Expose only RunChange to observers.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Transition {
    Submit(WriteIntent),
    Approve { actor: String },
    Reject { actor: String },
    Cancel,
    Expire,
    ReserveWrite,
    Complete { receipt: String },
}
impl Transition {
    fn phase(&self) -> RunPhase {
        match self {
            Self::Submit(_) => RunPhase::WaitingApproval,
            Self::Approve { .. } => RunPhase::Approved,
            Self::Reject { .. } => RunPhase::Rejected,
            Self::Cancel => RunPhase::Cancelled,
            Self::Expire => RunPhase::Expired,
            Self::ReserveWrite => RunPhase::Reconciling,
            Self::Complete { .. } => RunPhase::Completed,
        }
    }
    fn check(&self, previous: Option<RunPhase>) -> Result<()> {
        use RunPhase::{Approved, Reconciling, WaitingApproval};
        let allowed = match (previous, self) {
            (None, Self::Submit(intent)) => {
                [
                    &intent.agent,
                    &intent.definition_version,
                    &intent.tool_version,
                    &intent.call.name,
                    &intent.call.id,
                ]
                .iter()
                .all(|s| valid(s))
                    && intent.expires_at_ms > 0
                    && intent.call.arguments.is_object()
            }
            (Some(WaitingApproval), Self::Approve { actor } | Self::Reject { actor }) => {
                valid(actor)
            }
            (Some(WaitingApproval | Approved), Self::Cancel | Self::Expire)
            | (Some(Approved), Self::ReserveWrite) => true,
            (Some(Reconciling), Self::Complete { receipt }) => valid(receipt),
            _ => false,
        };
        if allowed {
            Ok(())
        } else {
            Err(Error::InvalidTransition)
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u8,
    key: String,
    changes: Vec<Transition>,
}

/// A checkpoint contains its short, append-only transition history (at most four entries).
#[derive(Clone, PartialEq)]
pub struct RunState(Record);

impl std::fmt::Debug for RunState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunState")
            .field("phase", &self.phase())
            .field("revision", &self.revision())
            .finish_non_exhaustive()
    }
}

impl RunState {
    /// Check the authenticated key before consuming an approval snapshot.
    pub fn belongs_to(&self, key: &RunKey) -> Result<bool> {
        Ok(self.0.key == key.encoded()?)
    }
    pub fn revision(&self) -> u64 {
        self.0.changes.len() as u64
    }
    pub fn phase(&self) -> RunPhase {
        self.0
            .changes
            .last()
            .expect("validated nonempty checkpoint")
            .phase()
    }
    pub fn intent(&self) -> &WriteIntent {
        match &self.0.changes[0] {
            Transition::Submit(intent) => intent,
            _ => unreachable!("validated submission"),
        }
    }
    pub fn actor(&self) -> Option<&str> {
        match self.0.changes.get(1) {
            Some(Transition::Approve { actor } | Transition::Reject { actor }) => Some(actor),
            _ => None,
        }
    }
    pub fn receipt(&self) -> Option<&str> {
        match self.0.changes.last() {
            Some(Transition::Complete { receipt }) => Some(receipt),
            _ => None,
        }
    }
    pub fn changes_since(&self, revision: u64) -> impl Iterator<Item = RunChange> + '_ {
        self.0
            .changes
            .iter()
            .enumerate()
            .map(|(index, change)| RunChange {
                revision: index as u64 + 1,
                phase: change.phase(),
            })
            .filter(move |event| event.revision > revision)
    }
    /// Called by store implementations inside one exclusive transaction.
    pub fn advance(
        key: &RunKey,
        current: Option<&Self>,
        expected: u64,
        transition: Transition,
    ) -> Result<Self> {
        if current.map_or(0, Self::revision) != expected {
            return Err(Error::Conflict);
        }
        transition.check(current.map(Self::phase))?;
        let encoded = key.encoded()?;
        let mut record = match current {
            None => Record {
                format: 1,
                key: encoded,
                changes: Vec::new(),
            },
            Some(old) if old.0.key == encoded => old.0.clone(),
            Some(_) => return Err(Error::Storage),
        };
        record.changes.push(transition);
        let next = Self(record);
        // Apply the same size, round-trip and transition checks as recovery.
        if expected == 0
            && Self::decode(key, &next.encode()?)
                .map_err(|_| Error::InvalidInput)?
                .intent()
                != next.intent()
        {
            return Err(Error::InvalidInput);
        }
        Ok(next)
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(&self.0).map_err(|_| Error::Storage)?;
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(Error::InvalidInput);
        }
        Ok(bytes)
    }
    pub fn decode(key: &RunKey, bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(Error::Storage);
        }
        let mut record: Record = serde_json::from_slice(bytes).map_err(|_| Error::Storage)?;
        Self::validate_record(key, &record)?;
        // Only the original submission must leave room for the actor and
        // receipt. Count its canonical bytes, not the whole restored history.
        let later = record.changes.split_off(1);
        serde_json::to_writer(CheckpointSpace(MAX_SUBMISSION_BYTES), &record)
            .map_err(|_| Error::Storage)?;
        record.changes.extend(later);
        Ok(Self(record))
    }

    fn validate_record(key: &RunKey, record: &Record) -> Result<()> {
        if record.format != 1
            || record.key != key.encoded()?
            || !(1..=4).contains(&record.changes.len())
        {
            return Err(Error::Storage);
        }
        let mut previous = None;
        for change in &record.changes {
            change.check(previous).map_err(|_| Error::Storage)?;
            previous = Some(change.phase());
        }
        Ok(())
    }
}

// Count encoded bytes without allocating another copy of the private payload.
struct CheckpointSpace(usize);

impl std::io::Write for CheckpointSpace {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or(std::io::ErrorKind::InvalidData)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Revision zero is create-only. The winning commit atomically persists state and events.
/// An interrupted commit has unknown outcome. Reload before making any further decision.
#[async_trait]
pub trait RunStore: Send + Sync {
    async fn load(&self, key: &RunKey) -> Result<Option<RunState>>;
    async fn commit(&self, key: &RunKey, expected: u64, transition: Transition)
    -> Result<RunState>;
}

mod template;
pub use template::{TemplateBytes, TemplateId, TemplateStore};
mod workflow;
pub use workflow::{
    WorkflowChange, WorkflowOutputReview, WorkflowPhase, WorkflowPlan, WorkflowReview,
    WorkflowState, WorkflowStore,
};
mod tool_loop;
pub use tool_loop::{LoopChange, LoopPhase, LoopPlan, LoopReview, LoopState, LoopStore};
mod budget;
pub use budget::{
    BudgetChange, BudgetKey, BudgetState, BudgetStore, MAX_MODEL_RESERVATIONS, ModelBudget,
    ModelReservation, ModelUsage, TaskChange, TaskPhase, TaskReceipt, TaskUpdate, TeamLedger,
    TeamLimits, TokenRates, UsageReview,
};
mod index;
mod instance;
pub use index::{InstanceIndex, InstanceRange, MAX_ENCODED_KEY_BYTES, MAX_SCAN_LIMIT};
pub use instance::{
    DeliveryStatus, Exchange, InstanceCommand, InstanceKey, InstancePhase, InstanceState,
    InstanceStore, InterruptionReview, MAX_EVENT_BYTES, MAX_EVENT_IDS,
};
mod outbox;
pub use outbox::{OutboxCommand, OutboxGuard, OutboxState, OutboxStatus, OutboxStore};

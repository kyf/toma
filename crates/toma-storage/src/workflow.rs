//! Fixed workflows count a tool call and its result as ONE action. The
//! ToolLoop log counts two separate actions and cannot be used for this.
mod write;
use crate::{MAX_CHECKPOINT_BYTES, ModelBudget, RunKey, TemplateStore, valid};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use toma_core::{ActionKind, Error, Reply, Result, ToolCall, Turn};

pub use crate::{LoopPlan as WorkflowPlan, LoopReview as WorkflowReview};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkflowPhase {
    Ready,
    InFlight,
    WaitingWrite,
    WaitingApproval,
    Rejected,
    Completed,
    Interrupted,
}

/// Metadata for a host decision on the exact validated final output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowOutputReview {
    pub actor: String,
    pub approved: bool,
    pub reviewed_revision: u64,
    pub reviewed_at_ms: u64,
}

/// Trusted store operations. Never accept these commands from model output.
#[derive(Clone)]
pub enum WorkflowChange {
    Create {
        plan: WorkflowPlan,
        input: String,
        first: ActionKind,
        started_at_ms: u64,
        expires_at_ms: u64,
        max_steps: u32,
    },
    Claim {
        max_steps: u32,
        expires_at_ms: u64,
    },
    Append {
        call: Option<ToolCall>,
        turn: Turn,
        metered_input: Option<u64>,
        next: ActionKind,
    },
    Write {
        transition: crate::Transition,
        max_steps: u32,
        expires_at_ms: u64,
    },
    ShareWriteStatus {
        next: ActionKind,
        max_steps: u32,
        expires_at_ms: u64,
    },
    Complete(Value),
    RequestApproval(Value),
    ReviewOutput {
        actor: String,
        approved: bool,
        reviewed_at_ms: u64,
        expires_at_ms: u64,
    },
    CloseInterrupted {
        actor: String,
        evidence: String,
        reviewed_at_ms: u64,
    },
}

/// Private checkpoint, including the original user input and typed arguments.
/// A trusted host rechecks the workflow and policy before any dispatch or delivery.
#[derive(Clone, PartialEq)]
pub struct WorkflowState(Record);

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u8,
    key: String,
    plan: WorkflowPlan,
    started_at_ms: u64,
    expires_at_ms: u64,
    max_steps: u32,
    revision: u64,
    phase: WorkflowPhase,
    steps: u32,
    action: ActionKind,
    history: Vec<Turn>,
    metered_input: Option<u64>,
    remaining: Option<ModelBudget>,
    output: Value,
    review: Option<WorkflowReview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_review: Option<WorkflowOutputReview>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    writes: Vec<write::Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    removed_offset: Option<u32>,
}

impl WorkflowState {
    pub fn belongs_to(&self, key: &RunKey) -> Result<bool> {
        Ok(self.0.key == key.encoded()?)
    }
    pub fn plan(&self) -> &WorkflowPlan {
        &self.0.plan
    }
    pub fn revision(&self) -> u64 {
        self.0.revision
    }
    pub fn phase(&self) -> WorkflowPhase {
        self.0.phase
    }
    pub fn started_at_ms(&self) -> u64 {
        self.0.started_at_ms
    }
    pub fn expires_at_ms(&self) -> u64 {
        self.0.expires_at_ms
    }
    pub fn max_steps(&self) -> u32 {
        self.0.max_steps
    }
    pub fn steps(&self) -> u32 {
        self.0.steps
    }
    pub fn remaining_budget(&self) -> Option<ModelBudget> {
        self.0.remaining
    }
    pub fn history(&self) -> &[Turn] {
        &self.0.history
    }
    pub fn interruption_review(&self) -> Option<&WorkflowReview> {
        self.0.review.as_ref()
    }

    /// Private candidate. Only a trusted host may inspect this before approval.
    pub fn pending_output(&self) -> Option<&Value> {
        (self.phase() == WorkflowPhase::WaitingApproval).then_some(&self.0.output)
    }
    pub fn output_review(&self) -> Option<&WorkflowOutputReview> {
        self.0.output_review.as_ref()
    }

    /// InFlight reports the ambiguous action for review, never for replay.
    pub fn next_action(&self) -> Option<ActionKind> {
        matches!(
            self.phase(),
            WorkflowPhase::Ready | WorkflowPhase::InFlight | WorkflowPhase::WaitingWrite
        )
        .then_some(self.0.action)
    }
    /// Stored result only. For current authorization use InstancePool::read_workflow_output.
    pub fn output(&self) -> Option<&Value> {
        (self.phase() == WorkflowPhase::Completed).then_some(&self.0.output)
    }

    fn expected_format(&self) -> u8 {
        if !self.0.writes.is_empty() || self.0.removed_offset.is_some() {
            3
        } else if self.phase() == WorkflowPhase::WaitingApproval || self.output_review().is_some() {
            2
        } else {
            1
        }
    }

    fn validate(&self, key: &RunKey) -> Result<()> {
        let r = &self.0;
        r.plan.template.validate()?;
        if !self.belongs_to(key)?
            || r.started_at_ms == 0
            || r.expires_at_ms <= r.started_at_ms
            || !(1..=10_000).contains(&r.max_steps)
            || r.steps > r.max_steps
        {
            return Err(Error::InvalidInput);
        }
        let claimed = matches!(
            r.phase,
            WorkflowPhase::InFlight | WorkflowPhase::Interrupted
        );
        let revision =
            1 + 2 * u64::from(r.steps) + u64::from(claimed) + self.validate_writes(key)?;
        let decided = r.output_review.is_some();
        let pending = r.phase == WorkflowPhase::WaitingApproval;
        let has_output = r.phase == WorkflowPhase::Completed || pending;
        if (claimed && r.steps == r.max_steps)
            || r.format != self.expected_format()
            || r.revision != revision + u64::from(r.phase == WorkflowPhase::Interrupted || decided)
            || (!has_output && !r.output.is_null())
        {
            return Err(Error::InvalidTransition);
        }
        if let Some(review) = &r.output_review {
            let expected = if review.approved {
                WorkflowPhase::Completed
            } else {
                WorkflowPhase::Rejected
            };
            if r.phase != expected
                || !valid(&review.actor)
                || review.reviewed_revision != revision
                || !(r.started_at_ms..r.expires_at_ms).contains(&review.reviewed_at_ms)
            {
                return Err(Error::InvalidTransition);
            }
        } else if r.phase == WorkflowPhase::Rejected {
            return Err(Error::InvalidTransition);
        }
        if r.phase == WorkflowPhase::Interrupted {
            let review = r.review.as_ref().ok_or(Error::InvalidTransition)?;
            if !valid(&review.actor)
                || !valid(&review.evidence)
                || review.reviewed_at_ms < r.started_at_ms
                || review.claimed_revision != revision
                || review.step != r.steps + 1
                || review.action != r.action
                || review.template != r.plan.template
                || !r.history.is_empty()
                || !r.plan.bindings.is_empty()
                || r.plan.budget.is_some()
                || r.plan.prices.is_some()
                || r.remaining.is_some()
                || r.metered_input.is_some()
            {
                return Err(Error::InvalidTransition);
            }
            return Ok(());
        }
        if r.review.is_some()
            || r.plan.bindings.is_empty()
            || r.plan.budget.is_some() && r.plan.prices.is_none()
            || matches!(r.plan.prices, Some((_, 0)))
        {
            return Err(Error::InvalidTransition);
        }

        // Check the structural log here. Only Runtime can check the exact
        // host plan, including arguments and the arm selected by each result.
        let mut turns = r.history.iter();
        if !matches!(turns.next(), Some(Turn::User(_))) {
            return Err(Error::Protocol);
        }
        let mut tools = 0u32;
        let mut model = false;
        let mut writes = 0;
        while let Some(turn) = turns.next() {
            match turn {
                Turn::Assistant(Reply::Final(_)) if !model => model = true,
                Turn::Assistant(Reply::Call(call)) => {
                    tools += 1;
                    let Some(Turn::ToolResult { call_id, output }) = turns.next() else {
                        return Err(Error::Protocol);
                    };
                    if call.name.trim().is_empty() || *call_id != call.id {
                        return Err(Error::Protocol);
                    }
                    self.validate_call(tools + u32::from(model), tools, call, output)?;
                    writes += usize::from(call.id.starts_with("wf-write-"));
                }
                _ => return Err(Error::Protocol),
            }
        }
        let actions = tools + u32::from(model);
        let completed = has_output || r.phase == WorkflowPhase::Rejected;
        if writes != self.settled_writes().count()
            || actions > 128
            || r.steps != actions + u32::from(completed)
            || completed && r.action != ActionKind::Complete
            || r.action == ActionKind::Complete && actions == 0
            || r.action == ActionKind::Model && model
        {
            return Err(Error::InvalidTransition);
        }
        let balance = if model {
            debit(&r.plan, r.metered_input)?
        } else {
            if r.metered_input.is_some() {
                return Err(Error::InvalidTransition);
            }
            r.plan.budget
        };
        if balance != r.remaining {
            return Err(Error::InvalidTransition);
        }
        Ok(())
    }

    /// Compare the entire authorized snapshot under the store's write lock.
    pub fn advance(
        key: &RunKey,
        current: Option<&Self>,
        expected: Option<&Self>,
        change: WorkflowChange,
    ) -> Result<Self> {
        if current != expected {
            return Err(Error::Conflict);
        }
        let mut next = match (current, change) {
            (
                None,
                WorkflowChange::Create {
                    plan,
                    input,
                    first,
                    started_at_ms,
                    expires_at_ms,
                    max_steps,
                },
            ) => Record {
                format: 1,
                key: key.encoded()?,
                remaining: plan.budget,
                plan,
                started_at_ms,
                expires_at_ms,
                max_steps,
                revision: 0,
                phase: WorkflowPhase::Ready,
                steps: 0,
                action: first,
                history: vec![Turn::User(input)],
                metered_input: None,
                output: Value::Null,
                review: None,
                output_review: None,
                writes: Vec::new(),
                removed_offset: None,
            },
            (
                Some(old),
                WorkflowChange::Claim {
                    max_steps,
                    expires_at_ms,
                },
            ) if old.phase() == WorkflowPhase::Ready && old.0.action != ActionKind::Write => {
                if max_steps > old.max_steps() || expires_at_ms > old.expires_at_ms() {
                    return Err(Error::InvalidTransition);
                }
                if old.steps() >= max_steps {
                    return Err(Error::StepLimit);
                }
                Record {
                    phase: WorkflowPhase::InFlight,
                    max_steps,
                    expires_at_ms,
                    ..old.0.clone()
                }
            }
            (
                Some(old),
                WorkflowChange::ReviewOutput {
                    actor,
                    approved,
                    reviewed_at_ms,
                    expires_at_ms,
                },
            ) if old.phase() == WorkflowPhase::WaitingApproval => {
                if expires_at_ms > old.expires_at_ms() {
                    return Err(Error::InvalidTransition);
                }
                let mut r = old.0.clone();
                r.expires_at_ms = expires_at_ms;
                r.output_review = Some(WorkflowOutputReview {
                    actor,
                    approved,
                    reviewed_revision: old.revision(),
                    reviewed_at_ms,
                });
                r.phase = if approved {
                    WorkflowPhase::Completed
                } else {
                    r.output = Value::Null;
                    WorkflowPhase::Rejected
                };
                r
            }
            (
                Some(old),
                WorkflowChange::Write {
                    transition,
                    max_steps,
                    expires_at_ms,
                },
            ) => old.update_write(key, transition, max_steps, expires_at_ms)?,
            (
                Some(old),
                WorkflowChange::ShareWriteStatus {
                    next,
                    max_steps,
                    expires_at_ms,
                },
            ) if old.phase() == WorkflowPhase::WaitingWrite => {
                if old.steps() >= max_steps {
                    return Err(Error::StepLimit);
                }
                if max_steps > old.max_steps() || expires_at_ms > old.expires_at_ms() {
                    return Err(Error::InvalidTransition);
                }
                Record {
                    history: old.history_with_write_status()?,
                    steps: old.steps() + 1,
                    max_steps,
                    expires_at_ms,
                    phase: WorkflowPhase::Ready,
                    action: next,
                    ..old.0.clone()
                }
            }
            (Some(old), change) if old.phase() == WorkflowPhase::InFlight => {
                old.finish_claim(change)?
            }
            _ => return Err(Error::InvalidTransition),
        };
        next.revision += 1;
        let mut state = Self(next);
        state.0.format = state.expected_format();
        state.validate(key)?;
        Ok(state)
    }

    fn finish_claim(&self, change: WorkflowChange) -> Result<Record> {
        let mut r = self.0.clone();
        match change {
            WorkflowChange::Append {
                call,
                turn,
                metered_input,
                next,
            } => {
                match (r.action, call, &turn) {
                    (ActionKind::Model, None, Turn::Assistant(Reply::Final(_))) => {
                        r.remaining = debit(&r.plan, metered_input)?;
                        r.metered_input = metered_input;
                    }
                    (ActionKind::Tool, Some(call), Turn::ToolResult { call_id, .. })
                        if call.id == *call_id && metered_input.is_none() =>
                    {
                        r.history.push(Turn::Assistant(Reply::Call(call)));
                    }
                    _ => return Err(Error::Protocol),
                }
                r.history.push(turn);
                r.action = next;
                r.steps += 1;
                r.phase = WorkflowPhase::Ready;
            }
            WorkflowChange::Complete(output) if r.action == ActionKind::Complete => {
                r.output = output;
                r.steps += 1;
                r.phase = WorkflowPhase::Completed;
            }
            WorkflowChange::RequestApproval(output) if r.action == ActionKind::Complete => {
                r.output = output;
                r.steps += 1;
                r.phase = WorkflowPhase::WaitingApproval;
            }
            WorkflowChange::CloseInterrupted {
                actor,
                evidence,
                reviewed_at_ms,
            } => {
                r.review = Some(WorkflowReview {
                    actor,
                    evidence,
                    reviewed_at_ms,
                    claimed_revision: r.revision,
                    step: r.steps + 1,
                    action: r.action,
                    template: r.plan.template.clone(),
                });
                r.phase = WorkflowPhase::Interrupted;
                r.plan.bindings.clear();
                r.plan.prices = None;
                r.plan.budget = None;
                r.remaining = None;
                r.metered_input = None;
                if !r.writes.is_empty() {
                    r.removed_offset = Some((r.revision - 2 - 2 * u64::from(r.steps)) as u32);
                    r.writes.clear();
                }
                r.history.clear();
            }
            _ => return Err(Error::InvalidTransition),
        }
        Ok(r)
    }

    fn encoded_limit(&self) -> usize {
        // Leave room for a bounded actor, decision time and revision.
        if self.phase() == WorkflowPhase::WaitingWrite
            && self
                .pending_write()
                .is_some_and(|w| w.phase() == crate::RunPhase::WaitingApproval)
        {
            MAX_CHECKPOINT_BYTES - 4096
        } else if self.phase() == WorkflowPhase::WaitingApproval {
            MAX_CHECKPOINT_BYTES - 1024
        } else {
            MAX_CHECKPOINT_BYTES
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(&self.0).map_err(|_| Error::InvalidInput)?;
        if bytes.len() > self.encoded_limit()
            || serde_json::from_slice::<Record>(&bytes).as_ref().ok() != Some(&self.0)
        {
            return Err(Error::InvalidInput);
        }
        Ok(bytes)
    }

    pub fn decode(key: &RunKey, bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(Error::Storage);
        }
        let state = Self(serde_json::from_slice(bytes).map_err(|_| Error::Storage)?);
        state.validate(key).map_err(|_| Error::Storage)?;
        if bytes.len() > state.encoded_limit()
            || serde_json::to_vec(&state.0).map_err(|_| Error::Storage)? != bytes
        {
            return Err(Error::Storage);
        }
        Ok(state)
    }
}

fn debit(plan: &WorkflowPlan, input: Option<u64>) -> Result<Option<ModelBudget>> {
    match (plan.prices, input) {
        (None, None) => Ok(plan.budget),
        (Some((rates, cap)), Some(count)) => {
            let amount = rates.quote(count, cap)?;
            plan.budget.map(|b| b.after(amount)).transpose()
        }
        _ => Err(Error::InvalidTransition),
    }
}

/// A trusted host registry. Only an acknowledged claim authorizes dispatch.
#[async_trait]
pub trait WorkflowStore: TemplateStore {
    async fn load_workflow(&self, key: &RunKey) -> Result<Option<WorkflowState>>;
    async fn change_workflow(
        &self,
        key: &RunKey,
        expected: Option<&WorkflowState>,
        change: WorkflowChange,
    ) -> Result<WorkflowState>;
}

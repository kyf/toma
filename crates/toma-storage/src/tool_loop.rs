//! Host-owned ToolLoop checkpoints. Only Ready may be claimed. InFlight is
//! never replayed, including after a process exit or lost commit acknowledgement.
use super::{MAX_CHECKPOINT_BYTES, ModelBudget, RunKey, TemplateId, TemplateStore, TokenRates};
use super::{RunPhase, RunState, Transition};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use toma_core::{ActionKind, Error, Reply, Result, Turn};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoopPhase {
    Ready,
    InFlight,
    /// The nested approval owns this tool slot. Never dispatch as a normal tool.
    WaitingWrite,
    Completed,
    /// An authorized reviewer terminated an ambiguous claim without replay.
    Interrupted,
}

/// Evidence is an opaque host reference. A review does not certify that an
/// external operation succeeded, failed, or was rolled back.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopReview {
    pub actor: String,
    pub evidence: String,
    pub reviewed_at_ms: u64,
    pub claimed_revision: u64,
    pub step: u32,
    pub action: ActionKind,
    pub template: TemplateId,
}

/// Immutable execution inputs. The runtime checks the pinned template and
/// resolved host bindings on each new claim. Keep the binding data private.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopPlan {
    pub template: TemplateId,
    pub bindings: String,
    pub budget: Option<ModelBudget>,
    pub prices: Option<(TokenRates, u32)>,
}

/// Private payloads, never log or accept these transitions from an end user.
#[derive(Clone)]
pub enum LoopChange {
    Create {
        plan: LoopPlan,
        input: String,
        started_at_ms: u64,
        expires_at_ms: u64,
        max_steps: u32,
    },
    Claim {
        max_steps: u32,
        expires_at_ms: u64,
    },
    Append {
        turn: Turn,
        metered_input: Option<u64>,
    },
    Complete(Value),
    /// Commit the approval and suspend the parent in one transaction.
    WriteApproval {
        transition: Transition,
        max_steps: u32,
        expires_at_ms: u64,
    },
    /// Atomically fence one approved write. Only the caller which receives
    /// the successful commit may dispatch.
    ReserveWrite {
        max_steps: u32,
        expires_at_ms: u64,
    },
    /// Persist a confirmed receipt, without exposing it to the model.
    ConfirmWrite {
        receipt: String,
    },
    CloseInterrupted {
        actor: String,
        evidence: String,
        reviewed_at_ms: u64,
    },
}

/// Trusted storage view. Includes untrusted model content and sensitive tool
/// results. A revision is scoped to one exact RunKey. Use the runtime's
/// read_loop_output for delivery under current authorization and policy.
#[derive(Clone, PartialEq)]
pub struct LoopState(Record);

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u8,
    key: String,
    plan: LoopPlan,
    started_at_ms: u64,
    expires_at_ms: u64,
    max_steps: u32,
    revision: u64,
    phase: LoopPhase,
    history: Vec<Turn>,
    metered_inputs: Vec<u64>,
    remaining: Option<ModelBudget>,
    output: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review: Option<LoopReview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    write: Option<super::Record>,
}

impl LoopState {
    pub fn revision(&self) -> u64 {
        self.0.revision
    }
    pub fn phase(&self) -> LoopPhase {
        self.0.phase
    }
    pub fn plan(&self) -> &LoopPlan {
        &self.0.plan
    }
    pub fn belongs_to(&self, key: &RunKey) -> Result<bool> {
        Ok(self.0.key == key.encoded()?)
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
    /// Committed actions only. An InFlight action occupies the next slot.
    pub fn steps(&self) -> u32 {
        if let Some(review) = &self.0.review {
            return review.step - 1;
        }
        (self.0.history.len() - 1) as u32 + u32::from(self.0.phase == LoopPhase::Completed)
    }
    pub fn interruption_review(&self) -> Option<&LoopReview> {
        self.0.review.as_ref()
    }
    /// Trusted snapshot only. This approval is private to the parent loop.
    pub fn pending_write(&self) -> Option<RunState> {
        self.0.write.clone().map(RunState)
    }
    pub fn remaining_budget(&self) -> Option<ModelBudget> {
        self.0.remaining
    }
    pub fn history(&self) -> &[Turn] {
        &self.0.history
    }
    /// Previously stored value, without current policy or contract checks.
    pub fn output(&self) -> Option<&Value> {
        (self.0.phase == LoopPhase::Completed).then_some(&self.0.output)
    }
    /// For InFlight this identifies the ambiguous action for review only.
    pub fn next_action(&self) -> Option<ActionKind> {
        if matches!(
            self.0.phase,
            LoopPhase::Completed | LoopPhase::Interrupted | LoopPhase::WaitingWrite
        ) {
            return None;
        }
        match self.0.history.last()? {
            Turn::User(_) | Turn::ToolResult { .. } => Some(ActionKind::Model),
            Turn::Assistant(Reply::Call(_)) => Some(ActionKind::Tool),
            Turn::Assistant(Reply::Final(_)) => Some(ActionKind::Complete),
        }
    }

    fn debit(
        &self,
        balance: Option<ModelBudget>,
        input: Option<u64>,
    ) -> Result<Option<ModelBudget>> {
        match (self.0.plan.prices, input) {
            (None, None) => Ok(balance),
            (Some((rates, cap)), Some(count)) => {
                let amount = rates.quote(count, cap)?;
                balance.map(|b| b.after(amount)).transpose()
            }
            _ => Err(Error::InvalidTransition),
        }
    }

    fn validate(&self, key: &RunKey) -> Result<()> {
        self.0.plan.template.validate()?;
        if !self.belongs_to(key)?
            || self.0.started_at_ms == 0
            || self.0.expires_at_ms <= self.0.started_at_ms
            || !(1..=10_000).contains(&self.0.max_steps)
        {
            return Err(Error::InvalidInput);
        }
        if self.0.phase == LoopPhase::Interrupted {
            return self.validate_review();
        }
        let approval = self.validate_write(key)?;
        if self.0.review.is_some()
            || self.0.plan.bindings.is_empty()
            || self.0.plan.budget.is_some() && self.0.plan.prices.is_none()
            || matches!(self.0.plan.prices, Some((_, 0)))
            || !matches!(self.0.history.first(), Some(Turn::User(_)))
            || self.0.history.len() > self.0.max_steps as usize + 1
        {
            return Err(Error::InvalidInput);
        }
        let in_flight = self.0.phase == LoopPhase::InFlight;
        let completed = self.0.phase == LoopPhase::Completed;
        if self.steps() + u32::from(in_flight || approval > 0) > self.0.max_steps
            || self.0.revision != 1 + 2 * u64::from(self.steps()) + u64::from(in_flight) + approval
            || completed
                && !matches!(
                    self.0.history.last(),
                    Some(Turn::Assistant(Reply::Final(_)))
                )
            || !completed && !self.0.output.is_null()
        {
            return Err(Error::InvalidTransition);
        }
        let mut seen = HashSet::new();
        let mut inputs = self.0.metered_inputs.iter().copied();
        let mut remaining = self.0.plan.budget;
        for pair in self.0.history.windows(2) {
            match pair {
                [
                    Turn::User(_) | Turn::ToolResult { .. },
                    Turn::Assistant(reply),
                ] => {
                    if let Reply::Call(call) = reply
                        && (call.id.trim().is_empty()
                            || call.name.trim().is_empty()
                            || !seen.insert(&call.id))
                    {
                        return Err(Error::Protocol);
                    }
                    remaining = self.debit(remaining, inputs.next())?;
                }
                [
                    Turn::Assistant(Reply::Call(call)),
                    Turn::ToolResult { call_id, .. },
                ] if *call_id == call.id => {}
                _ => return Err(Error::Protocol),
            }
        }
        if inputs.next().is_some() || remaining != self.0.remaining {
            return Err(Error::InvalidTransition);
        }
        Ok(())
    }

    fn validate_write(&self, key: &RunKey) -> Result<u64> {
        let Some(write) = &self.0.write else {
            if self.0.format != 1 || self.phase() == LoopPhase::WaitingWrite {
                return Err(Error::InvalidTransition);
            }
            return Ok(0);
        };
        if self.phase() != LoopPhase::WaitingWrite {
            return Err(Error::InvalidTransition);
        }
        RunState::validate_record(key, write)?;
        let Some(Turn::Assistant(Reply::Call(call))) = self.history().last() else {
            return Err(Error::InvalidTransition);
        };
        let Transition::Submit(intent) = &write.changes[0] else {
            return Err(Error::InvalidTransition);
        };
        let executing = matches!(
            write.changes.last().map(Transition::phase),
            Some(RunPhase::Reconciling | RunPhase::Completed)
        );
        if self.0.format != if executing { 4 } else { 3 }
            || intent.agent != self.plan().template.name
            || intent.definition_version != self.plan().template.version
            || intent.call.name != call.name
            || intent.call.arguments != call.arguments
            || intent.expires_at_ms <= self.started_at_ms()
            || intent.expires_at_ms > self.expires_at_ms()
        {
            return Err(Error::InvalidTransition);
        }
        Ok(write.changes.len() as u64)
    }

    fn validate_review(&self) -> Result<()> {
        let r = self.0.review.as_ref().ok_or(Error::InvalidTransition)?;
        if self.0.format != 2
            || self.0.write.is_some()
            || !super::valid(&r.actor)
            || !super::valid(&r.evidence)
            || r.reviewed_at_ms < self.0.started_at_ms
            || r.template != self.0.plan.template
            || !(1..=self.0.max_steps).contains(&r.step)
            || (r.step % 2 == 1) != (r.action == ActionKind::Model)
            || r.claimed_revision != 2 * u64::from(r.step)
            || self.0.revision != r.claimed_revision + 1
            || !self.0.history.is_empty()
            || !self.0.plan.bindings.is_empty()
            || self.0.plan.prices.is_some()
            || self.0.plan.budget.is_some()
            || !self.0.metered_inputs.is_empty()
            || self.0.remaining.is_some()
            || !self.0.output.is_null()
        {
            return Err(Error::InvalidTransition);
        }
        Ok(())
    }

    fn advance_write(&self, key: &RunKey, change: Transition) -> Result<Self> {
        let previous = self.pending_write().ok_or(Error::InvalidTransition)?;
        let next = RunState::advance(key, Some(&previous), previous.revision(), change)?;
        Ok(Self(Record {
            format: 4,
            revision: self.revision() + 1,
            write: Some(next.0),
            ..self.0.clone()
        }))
    }

    /// Compare the full state that was authorized, not just its revision.
    pub fn advance(
        key: &RunKey,
        current: Option<&Self>,
        expected: Option<&Self>,
        change: LoopChange,
    ) -> Result<Self> {
        if current != expected {
            return Err(Error::Conflict);
        }
        let next = match (current, change) {
            (
                None,
                LoopChange::Create {
                    plan,
                    input,
                    started_at_ms,
                    expires_at_ms,
                    max_steps,
                },
            ) => Self(Record {
                format: 1,
                key: key.encoded()?,
                remaining: plan.budget,
                plan,
                started_at_ms,
                expires_at_ms,
                max_steps,
                revision: 1,
                phase: LoopPhase::Ready,
                history: vec![Turn::User(input)],
                metered_inputs: vec![],
                output: Value::Null,
                review: None,
                write: None,
            }),
            (
                Some(old),
                LoopChange::Claim {
                    max_steps,
                    expires_at_ms,
                },
            ) if old.0.phase == LoopPhase::Ready => {
                if max_steps > old.0.max_steps || expires_at_ms > old.0.expires_at_ms {
                    return Err(Error::InvalidTransition);
                }
                if old.steps() >= max_steps {
                    return Err(Error::StepLimit);
                }
                Self(Record {
                    phase: LoopPhase::InFlight,
                    revision: old.0.revision + 1,
                    max_steps,
                    expires_at_ms,
                    ..old.0.clone()
                })
            }
            (
                Some(old),
                LoopChange::Append {
                    turn,
                    metered_input,
                },
            ) if old.0.phase == LoopPhase::InFlight => {
                let mut next = old.clone();
                if matches!(turn, Turn::Assistant(_)) {
                    next.0.remaining = old.debit(old.0.remaining, metered_input)?;
                    if let Some(count) = metered_input {
                        next.0.metered_inputs.push(count);
                    }
                } else if metered_input.is_some() {
                    return Err(Error::InvalidTransition);
                }
                next.0.history.push(turn);
                next.0.phase = LoopPhase::Ready;
                next.0.revision += 1;
                next
            }
            (
                Some(old),
                LoopChange::WriteApproval {
                    transition,
                    max_steps,
                    expires_at_ms,
                },
            ) if matches!(old.phase(), LoopPhase::Ready | LoopPhase::WaitingWrite) => {
                if max_steps > old.max_steps() || expires_at_ms > old.expires_at_ms() {
                    return Err(Error::InvalidTransition);
                }
                if matches!(
                    transition,
                    Transition::ReserveWrite | Transition::Complete { .. }
                ) {
                    return Err(Error::InvalidTransition);
                }
                let previous = old.pending_write();
                let nested = RunState::advance(
                    key,
                    previous.as_ref(),
                    previous.as_ref().map_or(0, RunState::revision),
                    transition,
                )?;
                let pending = Self(Record {
                    format: 3,
                    phase: LoopPhase::WaitingWrite,
                    revision: old.revision() + 1,
                    max_steps,
                    expires_at_ms,
                    write: Some(nested.0),
                    ..old.0.clone()
                });
                // The parent includes the original arguments and the approval.
                // Reserve space in this outer record for later review metadata.
                if previous.is_none() && pending.encode()?.len() > MAX_CHECKPOINT_BYTES - 4096 {
                    return Err(Error::InvalidInput);
                }
                pending
            }
            (
                Some(old),
                LoopChange::ReserveWrite {
                    max_steps,
                    expires_at_ms,
                },
            ) => {
                if max_steps > old.max_steps() || expires_at_ms > old.expires_at_ms() {
                    return Err(Error::InvalidTransition);
                }
                let mut next = old.advance_write(key, Transition::ReserveWrite)?;
                next.0.max_steps = max_steps;
                next.0.expires_at_ms = expires_at_ms;
                next
            }
            (Some(old), LoopChange::ConfirmWrite { receipt }) => {
                old.advance_write(key, Transition::Complete { receipt })?
            }
            (Some(old), LoopChange::Complete(output)) if old.0.phase == LoopPhase::InFlight => {
                Self(Record {
                    phase: LoopPhase::Completed,
                    revision: old.0.revision + 1,
                    output,
                    ..old.0.clone()
                })
            }
            (
                Some(old),
                LoopChange::CloseInterrupted {
                    actor,
                    evidence,
                    reviewed_at_ms,
                },
            ) if old.phase() == LoopPhase::InFlight => {
                let template = old.plan().template.clone();
                let review = LoopReview {
                    actor,
                    evidence,
                    reviewed_at_ms,
                    claimed_revision: old.revision(),
                    step: old.steps() + 1,
                    action: old.next_action().ok_or(Error::InvalidTransition)?,
                    template: template.clone(),
                };
                // Build a minimal terminal record even if the original snapshot
                // was at the byte limit. Never carry forward private payloads.
                Self(Record {
                    format: 2,
                    key: old.0.key.clone(),
                    plan: LoopPlan {
                        template,
                        bindings: String::new(),
                        budget: None,
                        prices: None,
                    },
                    started_at_ms: old.started_at_ms(),
                    expires_at_ms: old.expires_at_ms(),
                    max_steps: old.max_steps(),
                    revision: old.revision() + 1,
                    phase: LoopPhase::Interrupted,
                    history: vec![],
                    metered_inputs: vec![],
                    remaining: None,
                    output: Value::Null,
                    review: Some(review),
                    write: None,
                })
            }
            _ => return Err(Error::InvalidTransition),
        };
        next.validate(key)?;
        Ok(next)
    }

    /// Both adapters reject data that cannot be recovered losslessly.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(&self.0).map_err(|_| Error::InvalidInput)?;
        if bytes.len() > MAX_CHECKPOINT_BYTES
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
        if serde_json::to_vec(&state.0).map_err(|_| Error::Storage)? != bytes {
            return Err(Error::Storage);
        }
        Ok(state)
    }
}

/// The template and loop must be in the same trusted registry. Only the caller
/// whose claim committed successfully may dispatch that one action.
#[async_trait]
pub trait LoopStore: TemplateStore {
    async fn load_loop(&self, key: &RunKey) -> Result<Option<LoopState>>;
    async fn change_loop(
        &self,
        key: &RunKey,
        expected: Option<&LoopState>,
        change: LoopChange,
    ) -> Result<LoopState>;
}

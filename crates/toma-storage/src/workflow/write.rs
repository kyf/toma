//! A nested WriteRun shares its parent's compare-and-swap transaction.
//! The transcript contains only a redacted call and a derived status.
use super::{Record, WorkflowPhase, WorkflowState};
use crate::{RunKey, RunPhase, RunState, Transition};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use toma_core::{ActionKind, Error, Reply, Result, ToolCall, Turn};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    step: u32,
    expires_at_ms: u64,
    record: crate::Record,
}

impl Entry {
    fn status(&self) -> Option<Value> {
        let code = match self.record.changes.last()?.phase() {
            RunPhase::Completed => "completed",
            RunPhase::Rejected => "rejected",
            RunPhase::Expired => "expired",
            RunPhase::Cancelled => "cancelled",
            _ => return None,
        };
        Some(json!({"completed": code=="completed", "status":code}))
    }
}

impl WorkflowState {
    fn entries(&self) -> (&[Entry], Option<&Entry>) {
        if self.phase() == WorkflowPhase::WaitingWrite
            && let Some((last, archived)) = self.0.writes.split_last()
        {
            return (archived, Some(last));
        }
        (&self.0.writes, None)
    }

    /// Private operation, even after approval. Never send this to the model.
    pub fn pending_write(&self) -> Option<RunState> {
        self.entries().1.map(|e| RunState(e.record.clone()))
    }

    pub fn pending_write_status(&self) -> Option<Value> {
        self.entries().1?.status()
    }

    pub fn settled_writes(&self) -> impl Iterator<Item = (u32, RunState)> + '_ {
        self.entries()
            .0
            .iter()
            .map(|e| (e.step, RunState(e.record.clone())))
    }

    pub(super) fn validate_writes(&self, key: &RunKey) -> Result<u64> {
        let r = &self.0;
        if let Some(offset) = r.removed_offset {
            if r.phase != WorkflowPhase::Interrupted
                || !r.writes.is_empty()
                || offset == 0
                || offset > 3 * r.steps
                || r.steps > 128
            {
                return Err(Error::InvalidTransition);
            }
            return Ok(u64::from(offset));
        }
        let (settled, pending) = self.entries();
        if r.writes.len() > 128
            || (r.phase == WorkflowPhase::WaitingWrite) != pending.is_some()
            || (pending.is_some() && (r.action != ActionKind::Write || r.steps >= r.max_steps))
            || (r.phase == WorkflowPhase::Interrupted && !r.writes.is_empty())
            || (r.action == ActionKind::Write
                && !matches!(r.phase, WorkflowPhase::Ready | WorkflowPhase::WaitingWrite))
        {
            return Err(Error::InvalidTransition);
        }
        let mut actions = HashSet::new();
        let mut last_step = 0;
        let mut deadline = u64::MAX;
        let mut offset = 0;
        for (i, e) in r.writes.iter().enumerate() {
            RunState::validate_record(key, &e.record)?;
            let Transition::Submit(intent) = &e.record.changes[0] else {
                return Err(Error::InvalidTransition);
            };
            if e.step <= last_step
                || e.expires_at_ms > deadline
                || e.expires_at_ms < r.expires_at_ms
                || intent.expires_at_ms <= r.started_at_ms
                || intent.expires_at_ms > e.expires_at_ms
                || intent.agent != r.plan.template.name
                || intent.definition_version != r.plan.template.version
                || !actions.insert((&intent.call.name, &intent.call.id))
            {
                return Err(Error::InvalidTransition);
            }
            last_step = e.step;
            deadline = e.expires_at_ms;
            offset += e.record.changes.len() as u64;
            if i < settled.len() {
                if e.status().is_none() || e.step > r.steps {
                    return Err(Error::InvalidTransition);
                }
                // A shared write counts once, with no ordinary claim.
                offset -= 1;
            } else if e.step != r.steps + 1 {
                return Err(Error::InvalidTransition);
            }
        }
        Ok(offset)
    }

    pub(super) fn validate_call(
        &self,
        step: u32,
        number: u32,
        call: &ToolCall,
        output: &Value,
    ) -> Result<()> {
        if let Some(entry) = self.entries().0.iter().find(|e| e.step == step) {
            let Transition::Submit(intent) = &entry.record.changes[0] else {
                return Err(Error::InvalidTransition);
            };
            if call.id != format!("wf-write-{number}")
                || call.name != intent.call.name
                || call.arguments != json!({})
                || entry.status().as_ref() != Some(output)
            {
                return Err(Error::Protocol);
            }
        } else if call.id != format!("wf-{number}") {
            return Err(Error::Protocol);
        }
        Ok(())
    }

    pub(super) fn update_write(
        &self,
        key: &RunKey,
        transition: Transition,
        max_steps: u32,
        expires_at_ms: u64,
    ) -> Result<Record> {
        if self.0.action != ActionKind::Write
            || !matches!(
                self.phase(),
                WorkflowPhase::Ready | WorkflowPhase::WaitingWrite
            )
            || expires_at_ms > self.expires_at_ms()
            || max_steps > self.max_steps()
        {
            return Err(Error::InvalidTransition);
        }
        if self.steps() >= max_steps {
            return Err(Error::StepLimit);
        }
        let old = self.pending_write();
        let nested = RunState::advance(
            key,
            old.as_ref(),
            old.as_ref().map_or(0, RunState::revision),
            transition,
        )?;
        let mut r = self.0.clone();
        if old.is_some() {
            r.writes.last_mut().ok_or(Error::InvalidTransition)?.record = nested.0;
        } else {
            r.writes.push(Entry {
                step: r.steps + 1,
                expires_at_ms,
                record: nested.0,
            });
        }
        r.max_steps = max_steps;
        r.expires_at_ms = expires_at_ms;
        r.phase = WorkflowPhase::WaitingWrite;
        Ok(r)
    }

    /// Preview the exact status-only transcript for a deterministic decision.
    pub fn history_with_write_status(&self) -> Result<Vec<Turn>> {
        let write = self.pending_write().ok_or(Error::InvalidTransition)?;
        let output = self
            .pending_write_status()
            .ok_or(Error::InvalidTransition)?;
        let mut history = self.0.history.clone();
        let number = history
            .iter()
            .filter(|t| matches!(t, Turn::ToolResult { .. }))
            .count()
            + 1;
        let id = format!("wf-write-{number}");
        history.push(Turn::Assistant(Reply::Call(ToolCall {
            id: id.clone(),
            name: write.intent().call.name.clone(),
            arguments: json!({}),
        })));
        history.push(Turn::ToolResult {
            call_id: id,
            output,
        });
        Ok(history)
    }
}

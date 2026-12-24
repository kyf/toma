//! Keep the full approval separate from the status-only model transcript.
use super::{LoopPhase, LoopState, Record, RunKey, RunPhase, RunState, Transition};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use toma_core::{Error, Reply, Result, ToolCall, Turn};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SettledWrite {
    step: u32,
    // A subsequent host may narrow the parent's deadline.
    expires_at_ms: u64,
    record: crate::Record,
}

fn status(record: &crate::Record) -> Option<Value> {
    let code = match record.changes.last()?.phase() {
        RunPhase::Completed => "completed",
        RunPhase::Rejected => "rejected",
        RunPhase::Expired => "expired",
        RunPhase::Cancelled => "cancelled",
        _ => return None,
    };
    Some(json!({"status":code}))
}

impl LoopState {
    /// A proposal for host approval, never an automatic grant of disclosure.
    pub fn pending_write_status(&self) -> Option<Value> {
        status(self.0.write.as_ref()?)
    }

    /// Private host records paired with their original tool step. Never send
    /// the records, actors, operation IDs or receipts to the model.
    pub fn settled_writes(&self) -> impl Iterator<Item = (u32, RunState)> + '_ {
        self.0
            .settled
            .iter()
            .map(|entry| (entry.step, RunState(entry.record.clone())))
    }

    fn check_write<'a>(
        &self,
        key: &RunKey,
        record: &'a crate::Record,
        call: &ToolCall,
        expires_at_ms: u64,
        operations: &mut HashSet<(&'a str, &'a str)>,
    ) -> Result<()> {
        RunState::validate_record(key, record)?;
        let Transition::Submit(intent) = &record.changes[0] else {
            return Err(Error::InvalidTransition);
        };
        if intent.agent != self.plan().template.name
            || intent.definition_version != self.plan().template.version
            || intent.call.name != call.name
            || intent.call.arguments != call.arguments
            || intent.expires_at_ms <= self.started_at_ms()
            || intent.expires_at_ms > expires_at_ms
            || expires_at_ms < self.expires_at_ms()
            || !operations.insert((&intent.call.name, &intent.call.id))
        {
            return Err(Error::InvalidTransition);
        }
        Ok(())
    }

    // Each settled write contributes N sub-transitions plus one handoff.
    // Two increments are already included in the ordinary tool step.
    pub(super) fn write_offset(&self) -> u32 {
        self.0
            .settled
            .iter()
            .map(|w| w.record.changes.len() as u32 - 1)
            .sum()
    }

    pub(super) fn validate_writes(&self, key: &RunKey) -> Result<u64> {
        let mut operations = HashSet::new();
        let mut previous = 0;
        for entry in &self.0.settled {
            let index = entry.step as usize;
            if entry.step <= previous || index >= self.history().len() {
                return Err(Error::InvalidTransition);
            }
            let [
                Turn::Assistant(Reply::Call(call)),
                Turn::ToolResult { call_id, output },
            ] = &self.history()[index - 1..=index]
            else {
                return Err(Error::InvalidTransition);
            };
            self.check_write(
                key,
                &entry.record,
                call,
                entry.expires_at_ms,
                &mut operations,
            )?;
            if *call_id != call.id || status(&entry.record).as_ref() != Some(output) {
                return Err(Error::InvalidTransition);
            }
            previous = entry.step;
        }
        let mut offset = u64::from(self.write_offset());
        let mut expected_format = 1;
        if let Some(write) = &self.0.write {
            let Some(Turn::Assistant(Reply::Call(call))) = self.history().last() else {
                return Err(Error::InvalidTransition);
            };
            self.check_write(key, write, call, self.expires_at_ms(), &mut operations)?;
            offset += write.changes.len() as u64;
            expected_format = match write.changes.last().map(Transition::phase) {
                Some(RunPhase::Reconciling | RunPhase::Completed) => 4,
                _ => 3,
            };
        }
        if self.0.write.is_some() != (self.phase() == LoopPhase::WaitingWrite)
            || self.0.format != self.format_with_history(expected_format)
            || self.0.removed_offset.is_some()
        {
            return Err(Error::InvalidTransition);
        }
        Ok(offset)
    }

    pub(super) fn format_with_history(&self, ordinary: u8) -> u8 {
        if self.0.settled.is_empty() {
            ordinary
        } else {
            5
        }
    }

    pub(super) fn share_write(&self, max_steps: u32, expires_at_ms: u64) -> Result<Self> {
        if max_steps > self.max_steps() || expires_at_ms > self.expires_at_ms() {
            return Err(Error::InvalidTransition);
        }
        let output = self
            .pending_write_status()
            .ok_or(Error::InvalidTransition)?;
        let Some(Turn::Assistant(Reply::Call(call))) = self.history().last() else {
            return Err(Error::InvalidTransition);
        };
        let mut next = Record {
            format: 5,
            phase: LoopPhase::Ready,
            revision: self.revision() + 1,
            max_steps,
            expires_at_ms,
            ..self.0.clone()
        };
        next.settled.push(SettledWrite {
            step: self.steps() + 1,
            expires_at_ms: self.expires_at_ms(),
            record: next.write.take().ok_or(Error::InvalidTransition)?,
        });
        next.history.push(Turn::ToolResult {
            call_id: call.id.clone(),
            output,
        });
        Ok(Self(next))
    }
}

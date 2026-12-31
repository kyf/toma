//! Bounded, host-owned history. An exchange owns each tool payload exactly once,
//! either in the contiguous model window or in its private execution record.
use super::*;
use serde_json::Value;
use std::collections::VecDeque;

/// A successful exchange. Only the input and validated answer are chat messages.
/// Steps are sensitive, unredacted data for the authenticated host.
pub struct ExchangeView<'a> {
    runtime: &'a Runtime,
    pub input: &'a Turn,
    pub steps: &'a [Turn],
    pub answer: &'a Turn,
}

/// Opt-in, bounded preview for a trusted application. Values are display text,
/// not executable JSON. Access control for business data remains with the host.
pub struct ToolPreview {
    pub name: String,
    pub arguments: String,
    pub result: String,
}

impl ExchangeView<'_> {
    /// Mask credentials before shortening the displayed text. Do not expose
    /// provider-assigned call IDs or the raw payloads via this view.
    pub fn tool_previews(&self) -> impl Iterator<Item = ToolPreview> + '_ {
        let mask = payload::Payload(self.runtime);
        self.steps.windows(2).filter_map(move |pair| match pair {
            [
                Turn::Assistant(Reply::Call(call)),
                Turn::ToolResult { call_id, output },
            ] if *call_id == call.id => Some(ToolPreview {
                name: mask.label(&call.name),
                arguments: mask.preview(&call.arguments),
                result: mask.preview(output),
            }),
            _ => None,
        })
    }
}

/// A non-delivered exchange, never replayed to a model or included in a summary.
/// A call without a result is a proposal with unknown outcome, not proof of execution.
pub struct Attempt {
    pub status: RunStatus,
    pub error: Error,
    pub turns: Vec<Turn>,
}

#[derive(Clone)]
struct Boundary {
    end: usize,
    private: Vec<Turn>,
}

#[derive(Default)]
pub(super) struct History {
    pub turns: Vec<Turn>,
    ends: Vec<Boundary>,
    attempts: VecDeque<Attempt>,
}

impl History {
    pub fn len(&self) -> usize {
        self.ends.len()
    }
    fn end(&self, count: usize) -> usize {
        if count == 0 {
            0
        } else {
            self.ends[count - 1].end
        }
    }
    pub fn fork(&self) -> Self {
        Self {
            turns: self.turns.clone(),
            ends: self.ends.clone(),
            attempts: VecDeque::new(),
        }
    }
    pub fn record(&mut self, private: Vec<Turn>) {
        self.ends.push(Boundary {
            end: self.turns.len(),
            private,
        });
    }
    pub fn rewind(&mut self, count: usize) -> Result<()> {
        let keep = self.len().checked_sub(count).ok_or(Error::InvalidInput)?;
        self.turns.truncate(self.end(keep));
        self.ends.truncate(keep);
        Ok(())
    }
    pub fn evict(&mut self) {
        let end = self.ends.remove(0).end;
        self.turns.drain(..end);
        for entry in &mut self.ends {
            entry.end -= end;
        }
    }
    pub fn compacted(&mut self, keep: usize) {
        let replaced = self.len() - keep;
        let removed = self.end(replaced) - 2;
        self.ends.drain(..replaced);
        for entry in &mut self.ends {
            entry.end -= removed;
        }
        self.ends.insert(
            0,
            Boundary {
                end: 2,
                private: vec![],
            },
        );
    }

    // Demotion is permanent. Revocation must not resurrect an older grant on a later turn.
    pub fn restrict(&mut self, rt: &Runtime, scope: &Scope) -> bool {
        let Some(replay) = &rt.replay else {
            return false;
        };
        let first = self.len().saturating_sub(replay.recent);
        let mut changed = false;
        for i in (0..self.len()).rev() {
            let start = self.end(i) + 1;
            let end = self.ends[i].end - 1;
            if start == end
                || (i >= first && rt.authorize_replay(scope, &self.turns[start..end]).is_ok())
            {
                continue;
            }
            self.ends[i].private = self.turns.drain(start..end).collect();
            for entry in &mut self.ends[i..] {
                entry.end -= end - start;
            }
            changed = true;
        }
        changed
    }

    // A sleeping instance discards this session after a successful delivery.
    // Move just the latest replayable steps into the checkpoint command.
    pub fn into_latest_model_steps(mut self) -> Vec<Turn> {
        let start = self.end(self.len() - 1);
        self.turns.pop(); // validated answer
        self.turns.split_off(start + 1)
    }

    pub fn begin(&mut self, input: Turn, capacity: usize) -> Pending<'_> {
        let start = self.turns.len();
        self.turns.push(input);
        Pending {
            history: self,
            start,
            capacity,
            committed: false,
        }
    }
}

impl Session<'_> {
    /// Iterate complete exchanges oldest first. Includes private raw tool arguments and outputs.
    pub fn exchanges(
        &self,
    ) -> impl ExactSizeIterator<Item = ExchangeView<'_>> + DoubleEndedIterator {
        self.history.ends.iter().enumerate().map(|(i, entry)| {
            let start = self.history.end(i);
            let turns = &self.history.turns[start..entry.end];
            ExchangeView {
                runtime: self.runtime,
                input: &turns[0],
                steps: if entry.private.is_empty() {
                    &turns[1..turns.len() - 1]
                } else {
                    &entry.private
                },
                answer: &turns[turns.len() - 1],
            }
        })
    }
    /// Display view. Never expose an intermediate reply as a validated answer.
    pub fn messages(&self) -> impl DoubleEndedIterator<Item = &Turn> {
        self.exchanges().flat_map(|e| [e.input, e.answer])
    }
    /// Bounded, local diagnostics. Not copied into forks or the model window.
    pub fn attempts(&self) -> impl ExactSizeIterator<Item = &Attempt> + DoubleEndedIterator {
        self.history.attempts.iter()
    }
}

pub(super) struct Pending<'a> {
    history: &'a mut History,
    start: usize,
    capacity: usize,
    committed: bool,
}
impl Pending<'_> {
    pub fn turns(&mut self) -> &mut Vec<Turn> {
        &mut self.history.turns
    }
    pub fn commit(mut self, answer: &Value, replay: bool, rt: &Runtime, scope: &Scope) -> bool {
        let turns = &mut self.history.turns;
        // Even when the provider returned JSON text, publish only the validated value.
        if matches!(turns.last(), Some(Turn::Assistant(Reply::Final(_)))) {
            turns.pop();
        }
        let steps = &turns[self.start + 1..];
        let hidden = !steps.is_empty()
            && (!replay
                || toma_context::validate_tool_steps(steps).is_err()
                || rt.authorize_replay(scope, steps).is_err());
        let private = if hidden {
            let mut items = turns.split_off(self.start + 1);
            // Custom strategies can use intermediate, unvalidated model text.
            items.retain(tool_step);
            items
        } else {
            vec![]
        };
        turns.push(Turn::Assistant(Reply::Final(answer.clone())));
        self.history.record(private);
        self.committed = true;
        hidden
    }
    pub fn fail(mut self, status: RunStatus, error: Error) {
        self.rollback(status, error);
    }
    fn rollback(&mut self, status: RunStatus, error: Error) {
        let turns = &mut self.history.turns;
        if matches!(status, RunStatus::TimedOut | RunStatus::Cancelled)
            || turns[self.start..].iter().any(tool_step)
        {
            let mut tail = turns.split_off(self.start);
            tail.retain(|t| !matches!(t, Turn::Assistant(Reply::Final(_))));
            if self.history.attempts.len() >= self.capacity {
                self.history.attempts.pop_front();
            }
            self.history.attempts.push_back(Attempt {
                status,
                error,
                turns: tail,
            });
        } else {
            turns.truncate(self.start);
        }
        self.committed = true;
    }
}
fn tool_step(turn: &Turn) -> bool {
    matches!(
        turn,
        Turn::Assistant(Reply::Call(_)) | Turn::ToolResult { .. }
    )
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.rollback(RunStatus::Cancelled, Error::Cancelled);
        }
    }
}

type Grant = dyn Fn(&Scope, &ToolCall) -> bool + Send + Sync;
pub(super) struct Replay {
    recent: usize,
    allow: Box<Grant>,
}
impl Runtime {
    /// Opt in to replaying ordinary native tool exchanges. The local, side-effect-free
    /// grant must check current record access, not just permission to invoke a tool.
    pub fn tool_replay(
        mut self,
        recent: usize,
        allow: impl Fn(&Scope, &ToolCall) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        if self.replay.is_some() || !(1..=1024).contains(&recent) {
            return Err(Error::Config("invalid tool replay policy".into()));
        }
        self.replay = Some(Replay {
            recent,
            allow: Box::new(allow),
        });
        Ok(self)
    }

    pub(super) fn supports_replay(&self, agent: &Agent) -> bool {
        self.replay.is_some()
            && agent.strategy.is_none()
            && agent.selected.is_empty()
            && !self.interactive_skills(&agent.definition)
            && agent.definition.skills.is_empty()
    }

    pub(super) fn authorize_replay(&self, scope: &Scope, steps: &[Turn]) -> Result<()> {
        for step in steps {
            if let Turn::Assistant(Reply::Call(call)) = step {
                if !matches!(
                    self.tools.get(&call.name).map(|e| &e.binding),
                    Some(Binding::Native(_))
                ) || !self.replay.as_ref().is_some_and(|p| (p.allow)(scope, call))
                {
                    return Err(Error::Denied);
                }
                if !self.policies.is_empty() {
                    let action = Action::CallTool(call.clone());
                    if !self.policies.iter().all(|p| p.allows(scope, &action)) {
                        return Err(Error::Denied);
                    }
                }
                self.check_tool_binding(scope, &call.name)?;
            }
        }
        Ok(())
    }
}

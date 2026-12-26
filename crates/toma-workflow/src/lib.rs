//! Bounded host-defined workflows. Only the runtime can execute an action.
use serde_json::Value;
use toma_core::{Action, Error, Reply, Result, ToolCall, Turn};
use toma_engine::Strategy;

/// Tool arguments are data, never a tool name or an authorization decision.
#[derive(serde::Serialize)]
pub enum WorkflowInput {
    /// The last completed step's value, or the user's string at the start.
    Previous,
    /// A host-supplied constant.
    Fixed(Value),
}

/// Both arms rejoin the enclosing sequence. The last value is proposed for
/// completion only after all required steps, including the common tail.
#[derive(serde::Serialize)]
pub enum WorkflowStep {
    /// Hold the validated final output until the host approves this snapshot.
    /// Allowed once, at the end of the outer sequence.
    Approval,
    /// Accept a value only. A model tool request fails the workflow.
    Model,
    Tool {
        name: String,
        input: WorkflowInput,
    },
    /// A version-pinned proposal for a separately authorized WriteTool.
    /// Only the terminal status may be passed to the remaining workflow.
    Write {
        name: String,
        version: String,
        input: WorkflowInput,
    },
    /// Read a required top-level JSON boolean. No string coercion or defaults.
    Branch {
        field: String,
        if_true: Vec<Self>,
        if_false: Vec<Self>,
    },
}

/// An immutable strategy shared by independent runs. Progress is derived from
/// the current exchange, never from a shared program counter or a model directive.
#[derive(serde::Serialize)]
pub struct Workflow {
    steps: Vec<WorkflowStep>,
}

impl Workflow {
    /// All referenced write aliases, including both arms of every branch.
    pub fn write_tools(&self) -> Vec<&str> {
        let mut names = Vec::new();
        let mut pending = self.steps.iter().collect::<Vec<_>>();
        while let Some(step) = pending.pop() {
            match step {
                WorkflowStep::Write { name, .. } => names.push(name.as_str()),
                WorkflowStep::Branch {
                    if_true, if_false, ..
                } => {
                    pending.extend(if_true);
                    pending.extend(if_false);
                }
                _ => {}
            }
        }
        names
    }

    /// Inspect ordinary tool references, including unselected branches.
    pub fn tools_allowed(&self, allowed: impl Fn(&str) -> bool) -> bool {
        let mut pending = self.steps.iter().collect::<Vec<_>>();
        while let Some(step) = pending.pop() {
            match step {
                WorkflowStep::Tool { name, .. } if !allowed(name) => return false,
                WorkflowStep::Branch {
                    if_true, if_false, ..
                } => {
                    pending.extend(if_true);
                    pending.extend(if_false);
                }
                _ => {}
            }
        }
        true
    }

    /// At most 128 nodes in total, eight nested branches and one model per
    /// path. This preserves the runtime's current whole-exchange budget format.
    pub fn new(steps: Vec<WorkflowStep>) -> Result<Self> {
        if matches!(steps.first(), Some(WorkflowStep::Branch { .. })) {
            return Err(Error::Config("branch requires a prior result".into()));
        }
        let (actions, mut remaining) = match steps.split_last() {
            Some((WorkflowStep::Approval, actions)) => (actions, 127),
            _ => (steps.as_slice(), 128),
        };
        validate(actions, 0, &mut remaining)?;
        Ok(Self { steps })
    }
}

// Return whether any path in this block includes a model.
fn validate(steps: &[WorkflowStep], depth: usize, remaining: &mut usize) -> Result<bool> {
    if steps.is_empty() || steps.len() > *remaining || depth > 8 {
        return Err(Error::Config("invalid workflow size or depth".into()));
    }
    *remaining -= steps.len();
    let mut has_model = false;
    for step in steps {
        let uses_model = match step {
            WorkflowStep::Tool { name, .. } => {
                if name.trim().is_empty() {
                    return Err(Error::Config("missing workflow tool".into()));
                }
                false
            }
            WorkflowStep::Approval => {
                return Err(Error::Config("approval must end the outer workflow".into()));
            }
            WorkflowStep::Write {
                name,
                version,
                input,
            } => {
                if [name, version].iter().any(|v| {
                    v.trim().is_empty() || v.len() > 256 || v.chars().any(char::is_control)
                }) || matches!(input, WorkflowInput::Fixed(v) if !v.is_object())
                {
                    return Err(Error::Config("invalid workflow write".into()));
                }
                false
            }
            WorkflowStep::Model => true,
            WorkflowStep::Branch {
                field,
                if_true,
                if_false,
            } => {
                if field.trim().is_empty() {
                    return Err(Error::Config("missing workflow condition".into()));
                }
                let left = validate(if_true, depth + 1, remaining)?;
                let right = validate(if_false, depth + 1, remaining)?;
                left || right
            }
        };
        if uses_model && has_model {
            return Err(Error::Config("multiple models on a workflow path".into()));
        }
        has_model |= uses_model;
    }
    Ok(has_model)
}

impl Strategy for Workflow {
    fn requires_output_approval(&self) -> bool {
        matches!(self.steps.last(), Some(WorkflowStep::Approval))
    }

    fn requires_checkpoint(&self) -> bool {
        self.requires_output_approval() || !self.write_tools().is_empty()
    }

    fn offer_model_tools(&self) -> bool {
        false
    }

    fn allow_text_previews(&self) -> bool {
        false
    }

    fn decide(&self, history: &[Turn]) -> Result<Action> {
        self.decide_checked(history, |_, _| Ok(()))
    }
}

impl Workflow {
    /// Validate each historical write against the private receipt ledger.
    /// The public transcript carries neither the arguments nor the receipt.
    pub fn decide_checked(
        &self,
        history: &[Turn],
        mut verify: impl FnMut(&ToolCall, &str) -> Result<()>,
    ) -> Result<Action> {
        let start = history
            .iter()
            .rposition(|turn| matches!(turn, Turn::User(_)))
            .ok_or(Error::Protocol)?;
        let (pairs, tail) = history[..start].as_chunks::<2>();
        if !tail.is_empty()
            || pairs
                .iter()
                .any(|pair| !matches!(pair, [Turn::User(_), Turn::Assistant(Reply::Final(_))]))
        {
            return Err(Error::Protocol);
        }
        let [Turn::User(text), rest @ ..] = &history[start..] else {
            return Err(Error::Protocol);
        };
        let user = Value::String(text.clone());
        let mut last = &user;
        let mut turns = rest.iter();
        let mut calls = 0;
        let mut pending = self.steps.iter().rev().collect::<Vec<_>>();
        while let Some(step) = pending.pop() {
            match step {
                WorkflowStep::Branch {
                    field,
                    if_true,
                    if_false,
                } => {
                    let condition = last
                        .get(field)
                        .and_then(Value::as_bool)
                        .ok_or(Error::InvalidOutput)?;
                    let arm = if condition { if_true } else { if_false };
                    pending.extend(arm.iter().rev());
                }
                // The runtime holds the result of Complete for host approval.
                // A model response or history turn can never count as approval.
                WorkflowStep::Approval => continue,
                WorkflowStep::Model => match turns.next() {
                    None => return Ok(Action::CallModel),
                    Some(Turn::Assistant(Reply::Final(value))) => last = value,
                    _ => return Err(Error::Protocol),
                },
                WorkflowStep::Write {
                    name,
                    version,
                    input,
                } => {
                    calls += 1;
                    let arguments = match input {
                        WorkflowInput::Previous => last,
                        WorkflowInput::Fixed(value) => value,
                    };
                    if !arguments.is_object() {
                        return Err(Error::InvalidInput);
                    }
                    let call = ToolCall {
                        id: format!("wf-write-{calls}"),
                        name: name.clone(),
                        arguments: arguments.clone(),
                    };
                    let Some(turn) = turns.next() else {
                        return Ok(Action::RequestWrite {
                            call,
                            version: version.clone(),
                        });
                    };
                    let Turn::Assistant(Reply::Call(public)) = turn else {
                        return Err(Error::Protocol);
                    };
                    if public.id != call.id
                        || public.name != call.name
                        || public.arguments != serde_json::json!({})
                    {
                        return Err(Error::Protocol);
                    }
                    verify(&call, version)?;
                    match turns.next() {
                        Some(Turn::ToolResult { call_id, output }) if call_id == &call.id => {
                            last = output
                        }
                        _ => return Err(Error::Protocol),
                    }
                }
                WorkflowStep::Tool { name, input } => {
                    calls += 1;
                    let id = format!("wf-{calls}");
                    let arguments = match input {
                        WorkflowInput::Previous => last,
                        WorkflowInput::Fixed(value) => value,
                    };
                    let Some(turn) = turns.next() else {
                        return Ok(Action::CallTool(ToolCall {
                            id,
                            name: name.clone(),
                            arguments: arguments.clone(),
                        }));
                    };
                    let Turn::Assistant(Reply::Call(call)) = turn else {
                        return Err(Error::Protocol);
                    };
                    if call.id != id || call.name != *name || call.arguments != *arguments {
                        return Err(Error::Protocol);
                    }
                    match turns.next() {
                        Some(Turn::ToolResult { call_id, output }) if call_id == &id => {
                            last = output
                        }
                        _ => return Err(Error::Protocol),
                    }
                }
            }
        }
        if turns.next().is_some() {
            return Err(Error::Protocol);
        }
        Ok(Action::Complete(last.clone()))
    }
}

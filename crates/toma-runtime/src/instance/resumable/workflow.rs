//! One fixed-workflow action per durable claim. A tool request and its
//! correlated result are stored together, unlike the model-led ToolLoop.
use super::{
    AgentInstance, Cancellation, InstancePool, Progress, SegmentOptions, TemplateId, now_ms,
};
use crate::ApprovalDecision;
use serde_json::Value;
use toma_core::{Action, ActionKind, Error, EventKind, Reply, Result, Scope, Turn};
use toma_storage::{RunKey, WorkflowChange, WorkflowPhase, WorkflowState, WorkflowStore};

/// Committed workflow progress. WaitingApproval never discloses the candidate.
pub struct WorkflowReport {
    pub run_id: u64,
    pub events: Vec<toma_core::RunEvent>,
    pub revision: u64,
    pub steps: u32,
    pub phase: WorkflowPhase,
    pub next_action: Option<ActionKind>,
    pub output: Option<Value>,
}

pub(super) struct BoundWorkflow<'a> {
    pub(super) root: AgentInstance<'a>,
    pub(super) state: WorkflowState,
    pub(super) action: Action,
    pub(super) max_steps: u32,
    pub(super) expires_at_ms: u64,
}

// A late, mismatched or lost acknowledgement cannot confer dispatch rights.
pub(super) async fn commit(
    store: &dyn WorkflowStore,
    key: &RunKey,
    old: Option<&WorkflowState>,
    change: WorkflowChange,
) -> Result<WorkflowState> {
    let expected = WorkflowState::advance(key, old, old, change.clone())?;
    let saved = store.change_workflow(key, old, change).await?;
    if saved != expected {
        return Err(Error::Storage);
    }
    Ok(saved)
}

// Reconstruct the arguments from the trusted plan, never from the public
// result. Demand one matching private record for every prior write.
fn verified_action(
    template: &super::super::AgentTemplate,
    state: &WorkflowState,
) -> Result<Action> {
    let plan = template.workflow.as_ref().ok_or(Error::Denied)?;
    let mut writes = state.settled_writes();
    let action = plan.decide_checked(state.history(), |call, version| {
        let (_, write) = writes.next().ok_or(Error::Storage)?;
        let intent = write.intent();
        if intent.call.name != call.name
            || intent.call.arguments != call.arguments
            || intent.tool_version != version
        {
            return Err(Error::Storage);
        }
        Ok(())
    })?;
    if writes.next().is_some() {
        return Err(Error::Storage);
    }
    if let Some(write) = state.pending_write() {
        let intent = write.intent();
        if !matches!(&action, Action::RequestWrite {call,version} if call.name==intent.call.name && call.arguments==intent.call.arguments && version==&intent.tool_version)
        {
            return Err(Error::Storage);
        }
    }
    Ok(action)
}

impl InstancePool<'_> {
    /// Start an explicitly pinned workflow. No model or tool runs here.
    pub async fn create_workflow(
        &self,
        store: &dyn WorkflowStore,
        key: &RunKey,
        template: &TemplateId,
        input: &str,
        cancel: &Cancellation,
    ) -> Result<u64> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if input.len() > toma_storage::MAX_CHECKPOINT_BYTES {
            return Err(Error::InvalidInput);
        }
        let started_at_ms = now_ms()?;
        let root = self.spawn(key.scope().clone(), &template.name, &template.version)?;
        let (max_steps, expires_at_ms) = root.limits_at(started_at_ms)?;
        let plan = root.execution_plan(store, true).await?;
        let first = root
            .session
            .agent
            .strategy()
            .decide(&[Turn::User(input.into())])?
            .kind();
        root.authorize(key, cancel, expires_at_ms)?;
        // Even hidden tool definitions are included in a persisted plan.
        root.check_tool_bindings()?;
        Ok(commit(
            store,
            key,
            None,
            WorkflowChange::Create {
                plan,
                input: input.into(),
                first,
                started_at_ms,
                expires_at_ms,
                max_steps,
            },
        )
        .await?
        .revision())
    }

    pub(super) async fn bind_workflow(
        &self,
        store: &dyn WorkflowStore,
        key: &RunKey,
        expected: u64,
        phase: WorkflowPhase,
        cancel: &Cancellation,
    ) -> Result<BoundWorkflow<'_>> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let state = store.load_workflow(key).await?.ok_or(Error::Denied)?;
        if !state.belongs_to(key)? {
            return Err(Error::Denied);
        }
        let id = &state.plan().template;
        let mut root = self.spawn(key.scope().clone(), &id.name, &id.version)?;
        if state.revision() != expected {
            return Err(Error::Conflict);
        }
        if state.phase() != phase {
            return Err(Error::InvalidTransition);
        }
        let (max_steps, expires_at_ms) = root.restore_limits(
            state.started_at_ms(),
            state.max_steps(),
            state.expires_at_ms(),
            state.steps(),
            matches!(phase, WorkflowPhase::Ready | WorkflowPhase::WaitingWrite),
            cancel,
        )?;
        if root.execution_plan(store, true).await? != *state.plan() {
            return Err(Error::Denied);
        }
        // A plain completion must not stand in for a reviewed result, even
        // if the stored candidate, history and template are otherwise valid.
        let gated = root.session.agent.strategy().requires_output_approval();
        if (phase == WorkflowPhase::Completed && gated != state.output_review().is_some())
            || (phase == WorkflowPhase::WaitingApproval && !gated)
        {
            return Err(Error::Storage);
        }
        // Re-run the deterministic decision function, never a model or a tool.
        // This verifies every previous call, its arguments, branch and result ID.
        let action = verified_action(root.control.lineage.last().ok_or(Error::Denied)?, &state)?;
        if action.kind() != state.next_action().unwrap_or(ActionKind::Complete) {
            return Err(Error::Storage);
        }
        root.authorize(key, cancel, expires_at_ms)?;
        Ok(BoundWorkflow {
            root,
            state,
            action,
            max_steps,
            expires_at_ms,
        })
    }

    /// Execute a single action at an acknowledged Ready revision. Reload after
    /// errors. An InFlight action is ambiguous and must never be retried.
    pub async fn advance_workflow(
        &self,
        store: &dyn WorkflowStore,
        key: &RunKey,
        expected: u64,
        cancel: &Cancellation,
    ) -> Result<WorkflowReport> {
        let BoundWorkflow {
            root,
            state,
            action,
            max_steps,
            expires_at_ms,
        } = self
            .bind_workflow(store, key, expected, WorkflowPhase::Ready, cancel)
            .await?;
        root.preflight_action(key, &action, cancel, expires_at_ms)?;
        let claim = commit(
            store,
            key,
            Some(&state),
            WorkflowChange::Claim {
                max_steps,
                expires_at_ms,
            },
        )
        .await?;
        root.authorize(key, cancel, expires_at_ms)?;
        log::debug!(target: "toma::scheduler",
            "event=checkpoint_claimed kind=workflow revision={} action={:?}",
            claim.revision(), action.kind());
        let segment = self
            .runtime
            .run_segment(
                root.session.agent,
                key.scope(),
                (
                    &mut state.history().to_vec(),
                    &mut toma_model::ModelState::default(),
                ),
                cancel,
                SegmentOptions {
                    previews: None,
                    control: Some(&root.control),
                    checkpoint: Some((&state).into()),
                },
            )
            .await;
        let change = match segment.output? {
            Progress::Yield(turn) => {
                let mut history = state.history().to_vec();
                let call = match (&action, &turn) {
                    (Action::CallModel, Turn::Assistant(Reply::Final(_))) => None,
                    (Action::CallTool(call), Turn::ToolResult { call_id, .. })
                        if call.id == *call_id =>
                    {
                        history.push(Turn::Assistant(Reply::Call(call.clone())));
                        Some(call.clone())
                    }
                    _ => return Err(Error::Protocol),
                };
                history.push(turn.clone());
                let next = root.session.agent.strategy().decide(&history)?.kind();
                let metered_input = segment.events.iter().find_map(|e| match e.kind {
                    EventKind::ModelReserved { input, .. } => Some(input),
                    _ => None,
                });
                WorkflowChange::Append {
                    call,
                    turn,
                    metered_input,
                    next,
                }
            }
            Progress::AwaitingApproval(value) if matches!(action, Action::Complete(_)) => {
                WorkflowChange::RequestApproval(value)
            }
            Progress::Complete(value) if matches!(action, Action::Complete(_)) => {
                WorkflowChange::Complete(value)
            }
            _ => return Err(Error::Protocol),
        };
        let saved = commit(store, key, Some(&claim), change).await?;
        if let (Action::Complete(raw), Some(value)) = (&action, saved.output()) {
            root.authorize_values(key, cancel, expires_at_ms, raw, value)?;
        } else {
            root.authorize(key, cancel, expires_at_ms)?;
        }
        log::debug!(target: "toma::scheduler",
            "run={} step={} event=checkpoint_saved kind=workflow revision={} phase={:?} next={:?}",
            segment.id, saved.steps(), saved.revision(), saved.phase(), saved.next_action());
        Ok(WorkflowReport {
            phase: saved.phase(),
            run_id: segment.id,
            events: segment.events,
            revision: saved.revision(),
            steps: saved.steps(),
            next_action: saved.next_action(),
            output: saved.output().cloned(),
        })
    }

    /// Decide on the exact private candidate. The trusted callback must
    /// authenticate and authorize the reviewer, returning Denied on failure.
    /// No result is delivered here. Reload after a lost acknowledgement.
    pub async fn review_workflow_output(
        &self,
        store: &dyn WorkflowStore,
        key: &RunKey,
        reviewed: &WorkflowState,
        reviewer: &Scope,
        cancel: &Cancellation,
        decide: impl FnOnce(&Scope, &RunKey, &Value) -> Result<ApprovalDecision>,
    ) -> Result<u64> {
        if reviewer.tenant != key.scope().tenant
            || toma_storage::InstanceKey::validate_scope(reviewer).is_err()
            || !reviewed.belongs_to(key)?
        {
            return Err(Error::Denied);
        }
        let BoundWorkflow {
            root,
            state,
            action,
            expires_at_ms,
            ..
        } = self
            .bind_workflow(
                store,
                key,
                reviewed.revision(),
                WorkflowPhase::WaitingApproval,
                cancel,
            )
            .await?;
        if &state != reviewed {
            return Err(Error::Conflict);
        }
        let Action::Complete(raw) = action else {
            return Err(Error::Storage);
        };
        let candidate = state.pending_output().ok_or(Error::InvalidTransition)?;
        let mut journal = self.runtime.open_journal(
            root.session.agent,
            key.scope(),
            SegmentOptions {
                previews: None,
                control: Some(&root.control),
                checkpoint: Some((&state).into()),
            },
        );
        let check = || {
            if self.runtime.audit.is_some() && journal.audit.is_none() {
                return Err(Error::Denied);
            }
            journal.record(EventKind::OutputReviewRequested);
            let value = root.validate_saved_output(key, cancel, expires_at_ms, &raw, candidate)?;
            root.authorize_values(key, cancel, expires_at_ms, &raw, &value)?;
            decide(reviewer, key, &value)
        };
        let result = check();
        journal.end(super::approval::status_for(&result), &result);
        let decision = result?;
        // The host or an observer can revoke authority during review.
        root.authorize_values(key, cancel, expires_at_ms, &raw, candidate)?;
        let saved = commit(
            store,
            key,
            Some(&state),
            WorkflowChange::ReviewOutput {
                actor: reviewer.subject.clone(),
                approved: decision == ApprovalDecision::Approve,
                reviewed_at_ms: now_ms()?,
                expires_at_ms,
            },
        )
        .await?;
        Ok(saved.revision())
    }

    /// Revalidate and read a committed result without reexecuting a node.
    pub async fn read_workflow_output(
        &self,
        store: &dyn WorkflowStore,
        key: &RunKey,
        expected: u64,
        cancel: &Cancellation,
    ) -> Result<Value> {
        let BoundWorkflow {
            root,
            state,
            action,
            expires_at_ms,
            ..
        } = self
            .bind_workflow(store, key, expected, WorkflowPhase::Completed, cancel)
            .await?;
        let Action::Complete(raw) = action else {
            return Err(Error::Storage);
        };
        root.recover_output(
            key,
            cancel,
            expires_at_ms,
            (&state).into(),
            &raw,
            state.output().ok_or(Error::InvalidTransition)?,
        )
    }

    /// Terminal review only, after the host has stopped the worker and checked
    /// any external effects. Expiry never grants a retry or an implicit refund.
    pub async fn close_interrupted_workflow(
        &self,
        store: &dyn WorkflowStore,
        key: &RunKey,
        reviewed: &WorkflowState,
        reviewer: &Scope,
        evidence: &str,
        confirm_stopped_and_reconciled: impl FnOnce(&Scope, &RunKey, &WorkflowState, &str) -> bool,
    ) -> Result<WorkflowState> {
        if reviewer.tenant != key.scope().tenant
            || toma_storage::InstanceKey::validate_scope(reviewer).is_err()
            || !reviewed.belongs_to(key)?
        {
            return Err(Error::Denied);
        }
        if evidence.trim().is_empty()
            || evidence.len() > 256
            || evidence.chars().any(char::is_control)
        {
            return Err(Error::InvalidInput);
        }
        let id = &reviewed.plan().template;
        let template = self.templates.get(id).ok_or(Error::Denied)?;
        let allowed = || (template.allowed)(key.scope(), None);
        let manifest = template.workflow_manifest()?;
        if !allowed() || store.load_template(id).await?.as_ref() != Some(&manifest) {
            return Err(Error::Denied);
        }
        let current = store.load_workflow(key).await?.ok_or(Error::Denied)?;
        if &current != reviewed {
            return Err(Error::Conflict);
        }
        if current.phase() != WorkflowPhase::InFlight {
            return Err(Error::InvalidTransition);
        }
        // The reviewed run must have been created for this exact template,
        // even if today's workflow has the same prefix. Closing an abandoned
        // claim does not require the old provider or credentials to be live.
        let (pinned, _): (String, serde::de::IgnoredAny) =
            serde_json::from_str(&current.plan().bindings).map_err(|_| Error::Storage)?;
        if pinned.as_bytes() != manifest.bytes() {
            return Err(Error::Denied);
        }
        if verified_action(template, &current)?.kind()
            != current.next_action().ok_or(Error::Storage)?
        {
            return Err(Error::Storage);
        }
        if !allowed()
            || !confirm_stopped_and_reconciled(reviewer, key, &current, evidence)
            || !allowed()
        {
            return Err(Error::Denied);
        }
        commit(
            store,
            key,
            Some(&current),
            WorkflowChange::CloseInterrupted {
                actor: reviewer.subject.clone(),
                evidence: evidence.into(),
                reviewed_at_ms: now_ms()?,
            },
        )
        .await
    }
}

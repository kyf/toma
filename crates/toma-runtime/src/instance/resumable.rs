//! One host-driven ToolLoop or fixed workflow action per claim. Never hold a database transaction
//! across model/tool I/O. A lost acknowledgement never grants dispatch rights.
use super::{AgentInstance, InstancePool, TemplateId, durable::now_ms};
use crate::{Cancellation, Progress, SegmentOptions};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;
use toma_core::{Action, ActionKind, Error, EventKind, Reply, Result, RunEvent, Turn};
use toma_storage::{LoopChange, LoopPhase, LoopPlan, LoopState, LoopStore, RunKey};

mod approval;
mod workflow;
pub use approval::{LoopApproval, WorkflowApproval};
pub use workflow::WorkflowReport;

/// Only committed metadata and a validated final result. Intermediate prompts,
/// assistant replies and tool arguments stay in the trusted checkpoint.
pub struct LoopReport {
    pub run_id: u64,
    pub events: Vec<RunEvent>,
    pub revision: u64,
    pub steps: u32,
    pub next_action: Option<ActionKind>,
    pub output: Option<Value>,
}

struct BoundLoop<'a> {
    root: AgentInstance<'a>,
    state: LoopState,
    max_steps: u32,
    expires_at_ms: u64,
}

// A revision alone cannot attest to the plan, claim limits, turn or final output.
// Match the acknowledged snapshot before granting dispatch or delivery rights.
async fn commit_loop(
    store: &dyn LoopStore,
    key: &RunKey,
    old: Option<&LoopState>,
    change: LoopChange,
) -> Result<LoopState> {
    let expected = LoopState::advance(key, old, old, change.clone())?;
    let saved = store.change_loop(key, old, change).await?;
    if saved != expected {
        return Err(Error::Storage);
    }
    Ok(saved)
}

fn final_candidate(state: &LoopState) -> Result<&Value> {
    match state.history().last() {
        Some(Turn::Assistant(Reply::Final(raw))) => Ok(raw),
        _ => Err(Error::InvalidTransition),
    }
}

impl AgentInstance<'_> {
    async fn loop_plan(&self, store: &dyn LoopStore) -> Result<LoopPlan> {
        self.execution_plan(store, false).await
    }

    async fn execution_plan(
        &self,
        store: &dyn toma_storage::TemplateStore,
        workflow: bool,
    ) -> Result<LoopPlan> {
        let template = self.control.lineage.last().ok_or(Error::Denied)?;
        let manifest = if workflow {
            template.workflow_manifest()?
        } else {
            template.loop_manifest()?
        };
        if store.load_template(&template.id).await?.as_ref() != Some(&manifest) {
            return Err(Error::Denied);
        }
        let def = template.agent.definition();
        let runtime = self.pool.runtime;
        runtime.check_durable_skills(def)?;
        let mut prepared = runtime.prepare(def)?;
        for name in &def.skills {
            crate::skills::append(
                &mut prepared.instructions,
                prepared.contract,
                &runtime.skills[name],
            );
        }
        let model = prepared.model;
        // Reject interactive or lossy bindings before claiming a durable action.
        if model.provider.uses_continuation()
            || prepared.specs.iter().any(|s| {
                runtime.tools.get(&s.name).is_some_and(|e| {
                    e.text_limit.is_some()
                        || matches!(
                            e.binding,
                            crate::Binding::Search(_) | crate::Binding::Plan(_)
                        )
                })
            })
        {
            return Err(Error::UnsupportedModel);
        }
        if let Some(profile) = &model.profile {
            profile.validate(&[], !workflow && !prepared.specs.is_empty(), false)?;
        }
        let counter = model.counter_budget();
        let prices = model.stored_prices()?;
        if def.run_budget.is_some() && prices.is_none()
            || def.token_budget.is_some() && counter.is_none()
            || !workflow
                && !prepared.specs.is_empty()
                && !model.provider.capabilities().tool_calling
        {
            return Err(Error::UnsupportedModel);
        }
        // Capabilities and schemas can drift even with an unchanged template ID.
        // Backend code, credentials and live authorization are always host-owned.
        let details = (
            def,
            prepared.instructions,
            prepared.specs,
            counter,
            model.provider.max_output_tokens(),
            runtime.audit.is_some(),
            runtime.policies.len(),
        );
        let bindings = if workflow {
            // Include the exact plan as well as resolved host capabilities.
            let plan = std::str::from_utf8(manifest.bytes()).map_err(|_| Error::Storage)?;
            serde_json::to_string(&(plan, details))
        } else {
            // Keep the original ToolLoop wire representation.
            serde_json::to_string(&details)
        }
        .map_err(|_| Error::InvalidInput)?;
        Ok(LoopPlan {
            template: template.id.clone(),
            bindings,
            budget: def.run_budget,
            prices,
        })
    }

    fn limits_at(&self, started: u64) -> Result<(u32, u64)> {
        let def = self.session.agent.definition();
        let max = self.pool.limits.tree_steps.min(def.max_steps);
        let lifetime = self
            .pool
            .limits
            .lifetime
            .as_millis()
            .min(u128::from(def.timeout_ms)) as u64;
        if lifetime == 0 {
            return Err(Error::Timeout);
        }
        Ok((max, started.checked_add(lifetime).ok_or(Error::Timeout)?))
    }

    fn restore_limits(
        &mut self,
        started: u64,
        previous_max: u32,
        previous_expiry: u64,
        steps: u32,
        needs_step: bool,
        cancel: &Cancellation,
    ) -> Result<(u32, u64)> {
        let (max, expires) = self.limits_at(started)?;
        let max_steps = max.min(previous_max);
        let expires_at_ms = expires.min(previous_expiry);
        if needs_step && steps >= max_steps {
            return Err(Error::StepLimit);
        }
        let now = now_ms()?;
        if now < started || now >= expires_at_ms {
            return Err(Error::Timeout);
        }
        let tree = Arc::get_mut(&mut self.control.tree).ok_or(Error::Unavailable)?;
        tree.deadline = tree
            .deadline
            .min(Instant::now() + Duration::from_millis(expires_at_ms - now));
        tree.remaining = max_steps.saturating_sub(steps).into();
        tree.cancel = cancel.clone();
        Ok((max_steps, expires_at_ms))
    }

    fn authorize(&self, key: &RunKey, cancel: &Cancellation, expires: u64) -> Result<()> {
        self.control.check_active(key.scope())?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if now_ms()? >= expires {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    fn authorize_completion(
        &self,
        key: &RunKey,
        cancel: &Cancellation,
        expires: u64,
        value: &Value,
    ) -> Result<()> {
        self.authorize(key, cancel, expires)?;
        let policies = &self.pool.runtime.policies;
        if !policies.is_empty() {
            let action = Action::Complete(value.clone());
            if !policies.iter().all(|p| p.allows(key.scope(), &action)) {
                return Err(Error::Denied);
            }
            self.authorize(key, cancel, expires)?;
        }
        Ok(())
    }

    // The validation callback can transform the candidate. A late policy
    // change for either representation must block the handoff.
    fn authorize_delivery(
        &self,
        key: &RunKey,
        cancel: &Cancellation,
        expires: u64,
        state: &LoopState,
    ) -> Result<()> {
        let value = state.output().ok_or(Error::InvalidTransition)?;
        let raw = final_candidate(state)?;
        self.authorize_values(key, cancel, expires, raw, value)
    }

    fn authorize_values(
        &self,
        key: &RunKey,
        cancel: &Cancellation,
        expires: u64,
        raw: &Value,
        value: &Value,
    ) -> Result<()> {
        if raw != value {
            self.authorize_completion(key, cancel, expires, raw)?;
        }
        self.authorize_completion(key, cancel, expires, value)
    }

    fn validate_saved_output(
        &self,
        key: &RunKey,
        cancel: &Cancellation,
        expires: u64,
        raw: &Value,
        saved: &Value,
    ) -> Result<Value> {
        self.authorize_completion(key, cancel, expires, raw)?;
        // Revalidate the original candidate. A typed result can be a string
        // that is not itself JSON and cannot be parsed a second time.
        let prepared = self.pool.runtime.prepare(self.session.agent.definition())?;
        let value = crate::output::validate(prepared.contract, key.scope(), raw.clone())?;
        if saved != &value {
            return Err(Error::InvalidOutput);
        }
        self.authorize_completion(key, cancel, expires, &value)?;
        Ok(value)
    }

    fn recover_output(
        &self,
        key: &RunKey,
        cancel: &Cancellation,
        expires_at_ms: u64,
        checkpoint: crate::Checkpoint,
        raw: &Value,
        saved: &Value,
    ) -> Result<Value> {
        let mut journal = self.pool.runtime.open_journal(
            self.session.agent,
            key.scope(),
            SegmentOptions {
                previews: None,
                control: Some(&self.control),
                checkpoint: Some(checkpoint),
            },
        );
        let result = (|| {
            if self.pool.runtime.audit.is_some() && journal.audit.is_none() {
                return Err(Error::Denied);
            }
            journal.record(EventKind::OutputRecoveryRequested);
            self.validate_saved_output(key, cancel, expires_at_ms, raw, saved)
                .map(Progress::Complete)
        })();
        let Progress::Complete(value) = journal.finish(result).output? else {
            return Err(Error::InvalidTransition);
        };
        // An observer or audit sink may revoke access even on Ended.
        self.authorize_values(key, cancel, expires_at_ms, raw, &value)?;
        Ok(value)
    }

    fn preflight_action(
        &self,
        key: &RunKey,
        action: &Action,
        cancel: &Cancellation,
        expires: u64,
    ) -> Result<()> {
        if matches!(action, Action::RequestWrite { .. }) {
            return Err(Error::Denied);
        }
        if let Action::CallTool(call) = action {
            let def = self.session.agent.definition();
            if !def.tools.contains(&call.name) && !def.isolated_tools.contains(&call.name) {
                return Err(Error::Denied);
            }
        }
        if !self
            .pool
            .runtime
            .policies
            .iter()
            .all(|p| p.allows(key.scope(), action))
        {
            return Err(Error::Denied);
        }
        self.authorize(key, cancel, expires)?;
        // A failed preflight must not turn a Ready step into an ambiguous claim.
        // Runtime repeats the check at dispatch after the asynchronous claim.
        match action {
            Action::CallModel if self.session.agent.strategy().offer_model_tools() => {
                self.check_tool_bindings()
            }
            Action::CallTool(call) => self
                .pool
                .runtime
                .check_tool_binding(key.scope(), &call.name),
            _ => Ok(()),
        }
    }
}

impl InstancePool<'_> {
    /// Save a new input under a host-assigned RunKey. The declaration must
    /// already be pinned in this store. This operation sends no model request.
    pub async fn create_loop(
        &self,
        store: &dyn LoopStore,
        key: &RunKey,
        template: &TemplateId,
        input: &str,
        cancel: &Cancellation,
    ) -> Result<u64> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let started_at_ms = now_ms()?;
        let root = self.spawn(key.scope().clone(), &template.name, &template.version)?;
        let (max_steps, expires_at_ms) = root.limits_at(started_at_ms)?;
        let plan = root.loop_plan(store).await?;
        root.authorize(key, cancel, expires_at_ms)?;
        root.check_tool_bindings()?;
        let state = commit_loop(
            store,
            key,
            None,
            LoopChange::Create {
                plan,
                input: input.into(),
                started_at_ms,
                expires_at_ms,
                max_steps,
            },
        )
        .await?;
        Ok(state.revision())
    }

    async fn bind_loop(
        &self,
        store: &dyn LoopStore,
        key: &RunKey,
        expected: u64,
        phase: LoopPhase,
        cancel: &Cancellation,
    ) -> Result<BoundLoop<'_>> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let old = store.load_loop(key).await?.ok_or(Error::Denied)?;
        if !old.belongs_to(key)? {
            return Err(Error::Denied);
        }
        let id = &old.plan().template;
        let mut root = self.spawn(key.scope().clone(), &id.name, &id.version)?;
        if old.revision() != expected {
            return Err(Error::Conflict);
        }
        if old.phase() != phase {
            return Err(Error::InvalidTransition);
        }
        let (max_steps, expires_at_ms) = root.restore_limits(
            old.started_at_ms(),
            old.max_steps(),
            old.expires_at_ms(),
            old.steps(),
            phase == LoopPhase::Ready,
            cancel,
        )?;
        if root.loop_plan(store).await? != *old.plan() {
            return Err(Error::Denied);
        }
        root.authorize(key, cancel, expires_at_ms)?;
        Ok(BoundLoop {
            root,
            state: old,
            max_steps,
            expires_at_ms,
        })
    }

    /// Recover a previously committed answer, without claiming or executing
    /// another step. The original deadline and current authorizations apply.
    /// Repeated reads may deliver the same answer more than once.
    pub async fn read_loop_output(
        &self,
        store: &dyn LoopStore,
        key: &RunKey,
        expected: u64,
        cancel: &Cancellation,
    ) -> Result<Value> {
        let BoundLoop {
            root,
            state,
            expires_at_ms,
            ..
        } = self
            .bind_loop(store, key, expected, LoopPhase::Completed, cancel)
            .await?;
        root.recover_output(
            key,
            cancel,
            expires_at_ms,
            (&state).into(),
            final_candidate(&state)?,
            state.output().ok_or(Error::InvalidTransition)?,
        )
    }

    /// Execute exactly one action at the supplied revision. On error inspect
    /// the checkpoint. InFlight is ambiguous and may never be claimed again.
    pub async fn advance_loop(
        &self,
        store: &dyn LoopStore,
        key: &RunKey,
        expected: u64,
        cancel: &Cancellation,
    ) -> Result<LoopReport> {
        let BoundLoop {
            root,
            state: old,
            max_steps,
            expires_at_ms,
        } = self
            .bind_loop(store, key, expected, LoopPhase::Ready, cancel)
            .await?;
        let action = root.session.agent.strategy().decide(old.history())?;
        root.preflight_action(key, &action, cancel, expires_at_ms)?;
        let claim = commit_loop(
            store,
            key,
            Some(&old),
            LoopChange::Claim {
                max_steps,
                expires_at_ms,
            },
        )
        .await?;
        root.authorize(key, cancel, expires_at_ms)?;
        log::debug!(target: "toma::scheduler",
            "event=checkpoint_claimed kind=loop revision={} action={:?}",
            claim.revision(), action.kind());
        let segment = self
            .runtime
            .run_segment(
                root.session.agent,
                key.scope(),
                (
                    &mut old.history().to_vec(),
                    &mut toma_model::ModelState::default(),
                ),
                cancel,
                SegmentOptions {
                    previews: None,
                    control: Some(&root.control),
                    checkpoint: Some((&old).into()),
                },
            )
            .await;
        let change = match segment.output? {
            Progress::Yield(turn) => {
                let metered_input = segment.events.iter().find_map(|e| match e.kind {
                    EventKind::ModelReserved { input, .. } => Some(input),
                    _ => None,
                });
                LoopChange::Append {
                    turn,
                    metered_input,
                }
            }
            Progress::Complete(value) => LoopChange::Complete(value),
            Progress::AwaitingApproval(_) => return Err(Error::InvalidTransition),
        };
        let saved = commit_loop(store, key, Some(&claim), change).await?;
        // A cancellation or a revoked binding during commit blocks delivery,
        // even though the durable action itself must not be redone.
        if saved.output().is_some() {
            root.authorize_delivery(key, cancel, expires_at_ms, &saved)?;
        } else {
            root.authorize(key, cancel, expires_at_ms)?;
        }
        log::debug!(target: "toma::scheduler",
            "run={} step={} event=checkpoint_saved kind=loop revision={} phase={:?} next={:?}",
            segment.id, saved.steps(), saved.revision(), saved.phase(), saved.next_action());
        Ok(LoopReport {
            run_id: segment.id,
            events: segment.events,
            revision: saved.revision(),
            steps: saved.steps(),
            next_action: saved.next_action(),
            output: saved.output().cloned(),
        })
    }
}

impl InstancePool<'_> {
    /// Close an ambiguous claim after the host has fenced the previous worker,
    /// authorized the reviewer and reconciled external evidence. No dispatch,
    /// implicit refund or lease stealing, even after the deadline.
    pub async fn close_interrupted_loop(
        &self,
        store: &dyn LoopStore,
        key: &RunKey,
        reviewed: &LoopState,
        reviewer: &toma_core::Scope,
        evidence: &str,
        confirm_stopped_and_reconciled: impl FnOnce(
            &toma_core::Scope,
            &RunKey,
            &LoopState,
            &str,
        ) -> bool,
    ) -> Result<LoopState> {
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
        if !allowed() || store.load_template(id).await?.as_ref() != Some(&template.loop_manifest()?)
        {
            return Err(Error::Denied);
        }
        let current = store.load_loop(key).await?.ok_or(Error::Denied)?;
        if &current != reviewed {
            return Err(Error::Conflict);
        }
        if current.phase() != LoopPhase::InFlight {
            return Err(Error::InvalidTransition);
        }
        if !allowed()
            || !confirm_stopped_and_reconciled(reviewer, key, &current, evidence)
            || !allowed()
        {
            return Err(Error::Denied);
        }
        commit_loop(
            store,
            key,
            Some(&current),
            LoopChange::CloseInterrupted {
                actor: reviewer.subject.clone(),
                evidence: evidence.into(),
                reviewed_at_ms: now_ms()?,
            },
        )
        .await
    }
}

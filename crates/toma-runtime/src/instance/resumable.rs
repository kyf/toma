//! One host-driven ToolLoop action per claim. Never hold a database transaction
//! across model/tool I/O. A lost acknowledgement never grants dispatch rights.
use super::{AgentInstance, InstancePool, TemplateId, durable::now_ms};
use crate::{Cancellation, Progress, SegmentOptions};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;
use toma_core::{Action, ActionKind, Error, EventKind, Result, RunEvent};
use toma_storage::{LoopChange, LoopPhase, LoopPlan, LoopState, LoopStore, RunKey};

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

impl AgentInstance<'_> {
    async fn loop_plan(&self, store: &dyn LoopStore) -> Result<LoopPlan> {
        let template = self.control.lineage.last().ok_or(Error::Denied)?;
        let manifest = template.manifest()?;
        if store.load_template(&template.id).await?.as_ref() != Some(&manifest) {
            return Err(Error::Denied);
        }
        let def = template.agent.definition();
        let runtime = self.pool.runtime;
        let prepared = runtime.prepare(def)?;
        let model = prepared.model;
        let counter = model.counter_budget();
        let prices = model.stored_prices()?;
        if def.run_budget.is_some() && prices.is_none()
            || def.token_budget.is_some() && counter.is_none()
            || !prepared.specs.is_empty() && !model.provider.capabilities().tool_calling
        {
            return Err(Error::UnsupportedModel);
        }
        // Capabilities and schemas can drift even with an unchanged template ID.
        // Backend code, credentials and live authorization are always host-owned.
        let bindings = serde_json::to_string(&(
            def,
            prepared.instructions,
            prepared.specs,
            counter,
            model.provider.max_output_tokens(),
            runtime.audit.is_some(),
            runtime.policies.len(),
        ))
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

    fn preflight(&self, key: &RunKey, state: &LoopState) -> Result<()> {
        let action = self.session.agent.strategy().decide(state.history())?;
        if let Action::CallTool(call) = &action {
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
            .all(|p| p.allows(key.scope(), &action))
        {
            return Err(Error::Denied);
        }
        Ok(())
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
        let state = store
            .change_loop(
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

    /// Execute exactly one action at the supplied revision. On error inspect
    /// the checkpoint. InFlight is ambiguous and may never be claimed again.
    pub async fn advance_loop(
        &self,
        store: &dyn LoopStore,
        key: &RunKey,
        expected: u64,
        cancel: &Cancellation,
    ) -> Result<LoopReport> {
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
        if old.phase() != LoopPhase::Ready {
            return Err(Error::InvalidTransition);
        }
        let (max, expires) = root.limits_at(old.started_at_ms())?;
        let max_steps = max.min(old.max_steps());
        let expires_at_ms = expires.min(old.expires_at_ms());
        if old.steps() >= max_steps {
            return Err(Error::StepLimit);
        }
        let now = now_ms()?;
        if now < old.started_at_ms() || now >= expires_at_ms {
            return Err(Error::Timeout);
        }
        let tree = Arc::get_mut(&mut root.control.tree).ok_or(Error::Unavailable)?;
        tree.deadline = tree
            .deadline
            .min(Instant::now() + Duration::from_millis(expires_at_ms - now));
        tree.remaining = (max_steps - old.steps()).into();
        tree.cancel = cancel.clone();
        if root.loop_plan(store).await? != *old.plan() {
            return Err(Error::Denied);
        }
        root.authorize(key, cancel, expires_at_ms)?;
        root.preflight(key, &old)?;
        root.authorize(key, cancel, expires_at_ms)?;
        let claim = store
            .change_loop(
                key,
                Some(&old),
                LoopChange::Claim {
                    max_steps,
                    expires_at_ms,
                },
            )
            .await?;
        root.authorize(key, cancel, expires_at_ms)?;
        let segment = self
            .runtime
            .run_segment(
                root.session.agent,
                key.scope(),
                old.history().to_vec(),
                cancel,
                SegmentOptions {
                    previews: None,
                    control: Some(&root.control),
                    checkpoint: Some(&old),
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
        };
        let saved = store.change_loop(key, Some(&claim), change).await?;
        // A cancellation or a revoked binding during commit blocks delivery,
        // even though the durable action itself must not be redone.
        root.authorize(key, cancel, expires_at_ms)?;
        if let Some(value) = saved.output() {
            let final_action = Action::Complete(value.clone());
            if !self
                .runtime
                .policies
                .iter()
                .all(|p| p.allows(key.scope(), &final_action))
            {
                return Err(Error::Denied);
            }
            root.authorize(key, cancel, expires_at_ms)?;
        }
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
        if !allowed() || store.load_template(id).await?.as_ref() != Some(&template.manifest()?) {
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
        store
            .change_loop(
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

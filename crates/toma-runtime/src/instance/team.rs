//! One manager owns one bounded ledger. Members are always real children.
mod stored;
use super::durable::now_ms;
use super::{AgentInstance, TemplateId};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
pub(crate) use stored::StoredTask;
pub use stored::StoredTeam;
use tokio::time::Instant;
pub use toma_coordination::TaskStatus;
use toma_coordination::{TaskBook, TaskSignal};
use toma_core::{Error, Result, RunReport, Scope};
use toma_storage::{
    BudgetChange, BudgetKey, BudgetState, BudgetStore, ModelReservation, TaskPhase, TaskUpdate,
};

pub struct Team<'a> {
    manager: AgentInstance<'a>,
    tasks: TaskBook,
}

pub struct DelegatedResult {
    pub task_id: String,
    pub member: TemplateId,
    pub instance_id: u64,
    pub run_id: u64,
    pub steps: u32,
    pub value: Value,
}

impl<'a> AgentInstance<'a> {
    /// Bind this manager to a single ledger for the rest of its lifetime.
    pub fn into_team(self, max_tasks: usize, max_in_flight: usize) -> Result<Team<'a>> {
        self.control.check_active(&self.session.scope)?;
        Ok(Team {
            manager: self,
            tasks: TaskBook::new(max_tasks, max_in_flight)?,
        })
    }
}

impl Team<'_> {
    pub fn remaining_steps(&self) -> u32 {
        self.manager.remaining_steps()
    }

    pub fn cancellation(&self) -> super::Cancellation {
        self.manager.cancellation()
    }

    /// Send an explicitly selected summary to the manager. No member output
    /// or history is ever automatically added to its conversation.
    pub async fn send(&mut self, input: &str) -> RunReport {
        self.manager.send(input).await
    }

    /// Metadata only. Keeping the team handle grants cancellation authority.
    pub fn status(&self, task_id: &str) -> Result<TaskStatus> {
        self.manager
            .control
            .check_active(&self.manager.session.scope)?;
        self.tasks.status(task_id)
    }

    pub fn cancel(&self, task_id: &str) -> Result<()> {
        self.tasks.cancel(task_id)
    }

    /// The trusted host chooses the input, pinned member and an explicit
    /// result acceptance rule. No implicit retries or detached child tasks.
    pub async fn delegate(
        &self,
        task_id: &str,
        member: &TemplateId,
        input: &str,
        ttl: Duration,
        accept: impl FnOnce(&Scope, &TemplateId, &Value) -> bool,
    ) -> Result<DelegatedResult> {
        if ttl.is_zero() || input.trim().is_empty() {
            return Err(Error::InvalidInput);
        }
        member.validate()?;
        let deadline = Instant::now()
            .checked_add(ttl)
            .ok_or(Error::InvalidInput)?
            .min(self.manager.control.deadline());
        let scope = &self.manager.session.scope;
        self.manager.control.check_active(scope)?;
        let lease = self.tasks.claim(task_id, deadline)?;
        let result = async {
            let mut child = self.manager.child(&member.name, &member.version)?;
            child.control.task = Some(lease.signal());
            run_child(&mut child, task_id, input, accept).await
        }
        .await;
        if self.manager.control.tree.cancel.is_cancelled() {
            return lease.finish(Err(Error::Cancelled));
        }
        lease.finish(result)
    }
}

async fn run_child(
    child: &mut AgentInstance<'_>,
    task_id: &str,
    input: &str,
    accept: impl FnOnce(&Scope, &TemplateId, &Value) -> bool,
) -> Result<DelegatedResult> {
    child.control.check_active(&child.session.scope)?;
    let report = child.send(input).await;
    let value = report.output?;
    // The host's quota guard may revoke a permission on release.
    // End the worker's permit before reviewing its result.
    drop(child._permit.take());
    let scope = &child.session.scope;
    if let Some(task) = &child.control.stored {
        task.check().await?;
    }
    child.control.check_active(scope)?;
    if !accept(scope, child.template(), &value) {
        return Err(Error::Denied);
    }
    child.control.check_active(scope)?;
    Ok(DelegatedResult {
        task_id: task_id.to_owned(),
        member: child.template().clone(),
        instance_id: child.id(),
        run_id: report.id,
        steps: report.steps,
        value,
    })
}

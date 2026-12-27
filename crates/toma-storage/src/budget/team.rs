//! Team accounting is part of the model account, never a second transaction.
use super::{BudgetChange, BudgetKey, ModelReservation, TokenRates};
use crate::{TemplateId, valid};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    time::{SystemTime, UNIX_EPOCH},
};
use toma_core::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamLimits {
    pub manager: TemplateId,
    pub model: String,
    pub rates: TokenRates,
    pub steps: u32,
    pub max_tasks: u16,
    pub max_active: u16,
    /// Absolute host deadline, including time spent offline.
    pub expires_at_ms: u64,
}

impl TeamLimits {
    fn validate(&self) -> Result<()> {
        self.manager.validate()?;
        if !valid(&self.model)
            || self.steps == 0
            || self.expires_at_ms == 0
            || !(1..=128).contains(&self.max_tasks)
            || !(1..=self.max_tasks).contains(&self.max_active)
        {
            return Err(Error::InvalidInput);
        }
        Ok(())
    }
}

fn now_ms() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Timeout)?
        .as_millis()
        .try_into()
        .map_err(|_| Error::Timeout)
}

// Keep space for all 128 terminal receipts and the largest possible later
// usage review for each hold, including escaped identifiers, within 1 MiB.
pub(super) const MAX_TEAM_RESERVATIONS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskPhase {
    Running,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
    /// Explicit host closure after a lost worker. Never a new dispatch grant.
    Interrupted,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskReceipt {
    id: String,
    member: TemplateId,
    expires_at_ms: u64,
    phase: TaskPhase,
    steps: u32,
    calls: Vec<(u32, String)>,
}

impl TaskReceipt {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn member(&self) -> &TemplateId {
        &self.member
    }
    pub fn phase(&self) -> TaskPhase {
        self.phase
    }
    pub fn steps(&self) -> u32 {
        self.steps
    }
    pub fn expires_at_ms(&self) -> u64 {
        self.expires_at_ms
    }
    /// Ordered pairs of local step number and host reservation ID.
    pub fn calls(&self) -> &[(u32, String)] {
        &self.calls
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamLedger {
    limits: TeamLimits,
    admitted: u16,
    remaining_steps: u32,
    closed: bool,
    tasks: Vec<TaskReceipt>,
}

/// Trusted host operations. Use StoredTeam for authorization and dispatch.
pub enum TaskUpdate {
    Claim {
        manager: TemplateId,
        member: TemplateId,
        task_id: String,
        expires_at_ms: u64,
    },
    Charge {
        task_id: String,
        step: u32,
    },
    Reserve {
        task_id: String,
        step: u32,
        item: ModelReservation,
    },
    End {
        task_id: String,
        phase: TaskPhase,
    },
    /// Close admission and cancel all live tasks, retaining spent amounts.
    Close,
}

pub struct TaskChange {
    key: BudgetKey,
    update: TaskUpdate,
}

impl TaskUpdate {
    /// Bind the command to the intended scope and account before storage.
    pub fn for_account(self, key: &BudgetKey) -> BudgetChange {
        BudgetChange::Task(Box::new(TaskChange {
            key: key.clone(),
            update: self,
        }))
    }
}

impl TeamLedger {
    pub(super) fn open(limits: TeamLimits) -> Result<Self> {
        limits.validate()?;
        if now_ms()? >= limits.expires_at_ms {
            return Err(Error::Timeout);
        }
        Ok(Self {
            admitted: 0,
            remaining_steps: limits.steps,
            limits,
            closed: false,
            tasks: vec![],
        })
    }

    pub fn limits(&self) -> &TeamLimits {
        &self.limits
    }
    pub fn remaining_steps(&self) -> u32 {
        self.remaining_steps
    }
    pub fn closed(&self) -> bool {
        self.closed
    }
    pub fn tasks(&self) -> &[TaskReceipt] {
        &self.tasks
    }
    pub fn find(&self, id: &str) -> Option<&TaskReceipt> {
        self.tasks.iter().find(|t| t.id == id)
    }
    pub fn active(&self) -> usize {
        self.tasks
            .iter()
            .filter(|t| t.phase == TaskPhase::Running)
            .count()
    }

    pub fn check_running(&self, id: &str) -> Result<()> {
        let task = self.find(id).ok_or(Error::Denied)?;
        match task.phase {
            TaskPhase::Running if now_ms()? < task.expires_at_ms => Ok(()),
            TaskPhase::Running | TaskPhase::TimedOut => Err(Error::Timeout),
            TaskPhase::Cancelled => Err(Error::Cancelled),
            _ => Err(Error::Conflict),
        }
    }

    pub(super) fn apply(
        &mut self,
        key: &BudgetKey,
        change: TaskChange,
    ) -> Result<Option<ModelReservation>> {
        if change.key != *key {
            return Err(Error::Denied);
        }
        match change.update {
            TaskUpdate::Claim {
                manager,
                member,
                task_id,
                expires_at_ms,
            } => {
                if manager != self.limits.manager || manager.name == member.name {
                    return Err(Error::Denied);
                }
                member.validate()?;
                if !toma_core::valid_task_id(&task_id) {
                    return Err(Error::InvalidInput);
                }
                if self.find(&task_id).is_some() {
                    return Err(Error::Conflict);
                }
                if self.closed {
                    return Err(Error::Cancelled);
                }
                let expires_at_ms = expires_at_ms.min(self.limits.expires_at_ms);
                if now_ms()? >= expires_at_ms {
                    return Err(Error::Timeout);
                }
                if self.remaining_steps == 0 {
                    return Err(Error::StepLimit);
                }
                if self.tasks.len() >= usize::from(self.limits.max_tasks)
                    || self.active() >= usize::from(self.limits.max_active)
                {
                    return Err(Error::Full);
                }
                self.admitted += 1;
                self.tasks.push(TaskReceipt {
                    id: task_id,
                    member,
                    expires_at_ms,
                    phase: TaskPhase::Running,
                    steps: 0,
                    calls: vec![],
                });
            }
            TaskUpdate::Charge { task_id, step } => {
                self.check_running(&task_id)?;
                let task = self
                    .tasks
                    .iter_mut()
                    .find(|t| t.id == task_id)
                    .ok_or(Error::Denied)?;
                if task.steps.checked_add(1) != Some(step) {
                    return Err(Error::Conflict);
                }
                self.remaining_steps = self
                    .remaining_steps
                    .checked_sub(1)
                    .ok_or(Error::StepLimit)?;
                task.steps = step;
            }
            TaskUpdate::Reserve {
                task_id,
                step,
                item,
            } => {
                self.check_running(&task_id)?;
                if item.model != self.limits.model || item.rates != self.limits.rates {
                    return Err(Error::Denied);
                }
                let task = self
                    .tasks
                    .iter_mut()
                    .find(|t| t.id == task_id)
                    .ok_or(Error::Denied)?;
                if step == 0
                    || step != task.steps
                    || task.calls.last().is_some_and(|(n, _)| *n >= step)
                {
                    return Err(Error::Conflict);
                }
                task.calls.push((step, item.id.clone()));
                return Ok(Some(item));
            }
            TaskUpdate::End { task_id, phase } => {
                if phase == TaskPhase::Running {
                    return Err(Error::InvalidTransition);
                }
                if phase == TaskPhase::Completed {
                    self.check_running(&task_id)?;
                }
                let task = self
                    .tasks
                    .iter_mut()
                    .find(|t| t.id == task_id)
                    .ok_or(Error::Denied)?;
                if task.phase != TaskPhase::Running {
                    return Err(if task.phase == TaskPhase::Cancelled {
                        Error::Cancelled
                    } else {
                        Error::Conflict
                    });
                }
                if phase == TaskPhase::Completed && task.steps == 0 {
                    return Err(Error::InvalidTransition);
                }
                task.phase = phase;
            }
            TaskUpdate::Close => {
                self.closed = true;
                for task in &mut self.tasks {
                    if task.phase == TaskPhase::Running {
                        task.phase = TaskPhase::Cancelled;
                    }
                }
            }
        }
        Ok(None)
    }

    pub(super) fn validate(&self, reservations: &[ModelReservation]) -> Result<()> {
        self.limits.validate()?;
        if reservations.len() > MAX_TEAM_RESERVATIONS
            || self.tasks.len() != usize::from(self.admitted)
            || self.tasks.len() > usize::from(self.limits.max_tasks)
            || self.active() > usize::from(self.limits.max_active)
            || (self.closed && self.active() != 0)
        {
            return Err(Error::Storage);
        }
        let mut remaining = self.limits.steps;
        let mut ids = HashSet::new();
        let mut calls: HashMap<_, _> = reservations.iter().map(|r| (r.id.as_str(), r)).collect();
        for task in &self.tasks {
            task.member.validate()?;
            if !toma_core::valid_task_id(&task.id)
                || !ids.insert(&task.id)
                || task.member.name == self.limits.manager.name
                || task.expires_at_ms == 0
                || task.expires_at_ms > self.limits.expires_at_ms
                || (task.phase == TaskPhase::Completed && task.steps == 0)
            {
                return Err(Error::Storage);
            }
            remaining = remaining.checked_sub(task.steps).ok_or(Error::Storage)?;
            let mut last = 0;
            for (step, id) in &task.calls {
                let item = calls.remove(id.as_str()).ok_or(Error::Storage)?;
                if *step <= last
                    || *step > task.steps
                    || item.rates != self.limits.rates
                    || item.model != self.limits.model
                {
                    return Err(Error::Storage);
                }
                last = *step;
            }
        }
        if remaining != self.remaining_steps || !calls.is_empty() {
            return Err(Error::Storage);
        }
        Ok(())
    }
}

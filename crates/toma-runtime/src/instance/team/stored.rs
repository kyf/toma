use super::*;

#[derive(Clone)]
pub(in crate::instance) struct Account {
    store: Arc<dyn BudgetStore>,
    key: BudgetKey,
}

impl Account {
    async fn load(&self) -> Result<BudgetState> {
        self.store
            .load_budget(&self.key)
            .await?
            .ok_or(Error::Denied)
    }
    async fn change(&self, update: TaskUpdate) -> Result<()> {
        self.store
            .change_budget(&self.key, update.for_account(&self.key))
            .await
    }
}

#[derive(Clone)]
pub(crate) struct StoredTask {
    account: Account,
    id: String,
}

impl StoredTask {
    pub(crate) fn reservation(
        &self,
        key: &BudgetKey,
        step: u32,
        item: ModelReservation,
    ) -> Result<BudgetChange> {
        if *key != self.account.key {
            return Err(Error::Denied);
        }
        Ok(TaskUpdate::Reserve {
            task_id: self.id.clone(),
            step,
            item,
        }
        .for_account(key))
    }
    pub(crate) async fn charge(&self, step: u32) -> Result<()> {
        self.account
            .change(TaskUpdate::Charge {
                task_id: self.id.clone(),
                step,
            })
            .await
    }
    pub(crate) async fn check(&self) -> Result<()> {
        let snapshot = self.account.load().await?;
        snapshot
            .team()
            .ok_or(Error::Denied)?
            .check_running(&self.id)
    }
    // Poll only while a dispatch may be pending. No detached background task.
    pub(crate) async fn watch(&self) -> Error {
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if let Err(e) = self.check().await {
                return e;
            }
        }
    }
}

/// A root manager with a durable, non-replayable child task namespace.
/// The host must use a shared stored meter with stable per-dispatch IDs.
/// This handle only exposes delegation, not unaccounted manager turns.
pub struct StoredTeam<'a> {
    manager: AgentInstance<'a>,
    account: Account,
    expires_at_ms: u64,
}

impl<'a> AgentInstance<'a> {
    /// Attach to an existing team budget in the configured model meter.
    /// Opening the account is a separate, create-only host operation.
    pub async fn into_stored_team(self, key: BudgetKey) -> Result<StoredTeam<'a>> {
        let scope = &self.session.scope;
        if scope != key.scope() || self.control.lineage.len() != 1 {
            return Err(Error::Denied);
        }
        self.control.check_active(scope)?;
        let name = &self.session.agent.definition.model;
        let model = self
            .pool
            .runtime
            .models
            .get(name)
            .ok_or(Error::UnsupportedModel)?;
        let (store, rates) = model.team_meter()?;
        let account = Account { store, key };
        let state = account.load().await?;
        let ledger = state.team().ok_or(Error::Denied)?;
        let limits = ledger.limits();
        if limits.manager != *self.template() || limits.rates != rates || limits.model != *name {
            return Err(Error::Denied);
        }
        self.control.check_active(scope)?;
        if ledger.closed() {
            return Err(Error::Cancelled);
        }
        if now_ms()? >= limits.expires_at_ms {
            return Err(Error::Timeout);
        }
        Ok(StoredTeam {
            manager: self,
            account,
            expires_at_ms: limits.expires_at_ms,
        })
    }
}

impl StoredTeam<'_> {
    /// Only a live manager can inspect this account through the team handle.
    pub async fn snapshot(&self) -> Result<BudgetState> {
        let scope = &self.manager.session.scope;
        self.manager.control.check_active(scope)?;
        let saved = self.account.load().await?;
        self.manager.control.check_active(scope)?;
        Ok(saved)
    }

    pub async fn cancel(&self, task_id: &str) -> Result<()> {
        if !toma_core::valid_task_id(task_id) {
            return Err(Error::InvalidInput);
        }
        self.manager
            .control
            .check_active(&self.manager.session.scope)?;
        self.account
            .change(TaskUpdate::End {
                task_id: task_id.into(),
                phase: TaskPhase::Cancelled,
            })
            .await
    }

    /// Stop admission and all peers using the same account. A local instance
    /// cancellation alone cannot persist the owner's intent across processes.
    pub async fn close(&self) -> Result<()> {
        self.manager
            .control
            .check_active(&self.manager.session.scope)?;
        self.account.change(TaskUpdate::Close).await?;
        self.manager.cancellation().cancel();
        Ok(())
    }

    /// Claim once, charge every attempted step and store only outcome metadata.
    /// A lost future or interrupted commit requires host inspection. Never retry a dispatch.
    pub async fn delegate(
        &self,
        task_id: &str,
        member: &TemplateId,
        input: &str,
        ttl: Duration,
        accept: impl FnOnce(&Scope, &TemplateId, &Value) -> bool,
    ) -> Result<DelegatedResult> {
        if !toma_core::valid_task_id(task_id) || ttl.is_zero() || input.trim().is_empty() {
            return Err(Error::InvalidInput);
        }
        member.validate()?;
        let now = Instant::now();
        let wall = now_ms()?;
        let root_left = self.expires_at_ms.checked_sub(wall).ok_or(Error::Timeout)?;
        let deadline = now
            .checked_add(ttl.min(Duration::from_millis(root_left)))
            .ok_or(Error::InvalidInput)?
            .min(self.manager.control.deadline());
        let millis = u64::try_from(deadline.saturating_duration_since(now).as_millis())
            .map_err(|_| Error::Timeout)?;
        let expires_at_ms = wall.checked_add(millis).ok_or(Error::Timeout)?;
        let mut child = self.manager.child(&member.name, &member.version)?;
        let task = StoredTask {
            account: self.account.clone(),
            id: task_id.to_owned(),
        };
        child.control.task = Some(TaskSignal::until(deadline));
        child.control.stored = Some(task);
        child.control.check_active(&child.session.scope)?;
        self.account
            .change(TaskUpdate::Claim {
                manager: self.manager.template().clone(),
                member: member.clone(),
                task_id: task_id.into(),
                expires_at_ms,
            })
            .await?;
        let result = run_child(&mut child, task_id, input, accept).await;
        let phase = match &result {
            Ok(_) => TaskPhase::Completed,
            Err(Error::Cancelled) => TaskPhase::Cancelled,
            Err(Error::Timeout) => TaskPhase::TimedOut,
            Err(_) => TaskPhase::Failed,
        };
        let end = |phase| TaskUpdate::End {
            task_id: task_id.into(),
            phase,
        };
        match self.account.change(end(phase)).await {
            Err(Error::Timeout) if phase == TaskPhase::Completed => {
                self.account.change(end(TaskPhase::TimedOut)).await?;
                return Err(Error::Timeout);
            }
            other => other?,
        }
        let value = result?;
        child.control.check_active(&child.session.scope)?;
        Ok(value)
    }
}

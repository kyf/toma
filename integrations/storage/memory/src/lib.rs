//! Ephemeral store for an embedded host. Clones share one revision domain.
use async_trait::async_trait;
use std::{
    collections::{BTreeMap, HashMap},
    ops::Bound::Excluded,
    sync::{Arc, Mutex},
};
use toma_core::{Error, Result};
use toma_memory::{FactStore, MemoryChange, MemoryKey};
use toma_storage::{
    BudgetChange, BudgetKey, BudgetState, BudgetStore, InstanceCommand, InstanceIndex, InstanceKey,
    InstanceRange, InstanceState, InstanceStore, RunKey, RunState, RunStore, Transition,
};
use toma_storage::{LoopChange, LoopState, LoopStore};
use toma_storage::{OutboxCommand, OutboxState, OutboxStore};
use toma_storage::{TemplateBytes, TemplateId, TemplateStore};
use toma_storage::{WorkflowChange, WorkflowState, WorkflowStore};

#[derive(Clone, Default)]
pub struct MemoryStore {
    facts: Arc<Mutex<HashMap<MemoryKey, Vec<u8>>>>,
    runs: Arc<Mutex<HashMap<RunKey, RunState>>>,
    instances: Arc<Mutex<BTreeMap<String, InstanceState>>>,
    outboxes: Arc<Mutex<HashMap<InstanceKey, OutboxState>>>,
    budgets: Arc<Mutex<HashMap<BudgetKey, BudgetState>>>,
    templates: Arc<Mutex<HashMap<TemplateId, TemplateBytes>>>,
    loops: Arc<Mutex<HashMap<RunKey, LoopState>>>,
    workflows: Arc<Mutex<HashMap<RunKey, WorkflowState>>>,
}

#[async_trait]
impl LoopStore for MemoryStore {
    async fn load_loop(&self, key: &RunKey) -> Result<Option<LoopState>> {
        let map = self.loops.lock().map_err(|_| Error::Storage)?;
        Ok(map.get(key).cloned())
    }
    async fn change_loop(
        &self,
        key: &RunKey,
        expected: Option<&LoopState>,
        change: LoopChange,
    ) -> Result<LoopState> {
        let mut map = self.loops.lock().map_err(|_| Error::Storage)?;
        let next = LoopState::advance(key, map.get(key), expected, change)?;
        next.encode()?;
        map.insert(key.clone(), next.clone());
        Ok(next)
    }
}

#[async_trait]
impl WorkflowStore for MemoryStore {
    async fn load_workflow(&self, key: &RunKey) -> Result<Option<WorkflowState>> {
        let map = self.workflows.lock().map_err(|_| Error::Storage)?;
        Ok(map.get(key).cloned())
    }
    async fn change_workflow(
        &self,
        key: &RunKey,
        expected: Option<&WorkflowState>,
        change: WorkflowChange,
    ) -> Result<WorkflowState> {
        let mut map = self.workflows.lock().map_err(|_| Error::Storage)?;
        let next = WorkflowState::advance(key, map.get(key), expected, change)?;
        next.encode()?;
        map.insert(key.clone(), next.clone());
        Ok(next)
    }
}

#[async_trait]
impl TemplateStore for MemoryStore {
    async fn pin_template(&self, id: &TemplateId, template: TemplateBytes) -> Result<()> {
        id.validate()?;
        let mut map = self.templates.lock().map_err(|_| Error::Storage)?;
        match map.get(id) {
            Some(existing) if existing != &template => Err(Error::Conflict),
            Some(_) => Ok(()),
            None => {
                map.insert(id.clone(), template);
                Ok(())
            }
        }
    }
    async fn load_template(&self, id: &TemplateId) -> Result<Option<TemplateBytes>> {
        id.validate()?;
        let map = self.templates.lock().map_err(|_| Error::Storage)?;
        Ok(map.get(id).cloned())
    }
}

#[async_trait]
impl BudgetStore for MemoryStore {
    async fn load_budget(&self, key: &BudgetKey) -> Result<Option<BudgetState>> {
        let map = self.budgets.lock().map_err(|_| Error::Storage)?;
        Ok(map.get(key).cloned())
    }
    async fn change_budget(&self, key: &BudgetKey, change: BudgetChange) -> Result<()> {
        let mut map = self.budgets.lock().map_err(|_| Error::Storage)?;
        let next = BudgetState::advance(key, map.get(key).cloned(), change)?;
        // Match the persistent adapter's byte ceiling before committing.
        next.encode()?;
        map.insert(key.clone(), next);
        Ok(())
    }
}

#[async_trait]
impl RunStore for MemoryStore {
    async fn load(&self, key: &RunKey) -> Result<Option<RunState>> {
        Ok(self
            .runs
            .lock()
            .map_err(|_| Error::Storage)?
            .get(key)
            .cloned())
    }
    async fn commit(
        &self,
        key: &RunKey,
        expected: u64,
        transition: Transition,
    ) -> Result<RunState> {
        let mut map = self.runs.lock().map_err(|_| Error::Storage)?;
        let next = RunState::advance(key, map.get(key), expected, transition)?;
        map.insert(key.clone(), next.clone());
        Ok(next)
    }
}

#[async_trait]
impl OutboxStore for MemoryStore {
    async fn load_outbox(&self, key: &InstanceKey) -> Result<Option<OutboxState>> {
        Ok(self
            .outboxes
            .lock()
            .map_err(|_| Error::Storage)?
            .get(key)
            .cloned())
    }
    async fn change_outbox(&self, key: &InstanceKey, change: OutboxCommand) -> Result<OutboxState> {
        let encoded = key.encoded()?;
        // Always lock the instance first. Publish only after both encodings fit.
        let mut inboxes = self.instances.lock().map_err(|_| Error::Storage)?;
        let mut outboxes = self.outboxes.lock().map_err(|_| Error::Storage)?;
        let recipient = inboxes.get(&encoded).ok_or(Error::Denied)?;
        let current = outboxes.get(key);
        let (state, inbox) = OutboxState::advance(key, current.cloned(), recipient, change)?;
        if current.is_some_and(|old| old.revision() == state.revision()) {
            return Ok(state);
        }
        state.encode()?;
        if let Some(next) = inbox {
            next.encode()?;
            inboxes.insert(encoded, next);
        }
        outboxes.insert(key.clone(), state.clone());
        Ok(state)
    }
}

#[async_trait]
impl InstanceStore for MemoryStore {
    async fn load_instance(&self, key: &InstanceKey) -> Result<Option<InstanceState>> {
        let encoded = key.encoded()?;
        Ok(self
            .instances
            .lock()
            .map_err(|_| Error::Storage)?
            .get(&encoded)
            .cloned())
    }
    async fn change_instance(
        &self,
        key: &InstanceKey,
        expected: u64,
        change: InstanceCommand,
    ) -> Result<InstanceState> {
        let encoded = key.encoded()?;
        let mut map = self.instances.lock().map_err(|_| Error::Storage)?;
        let next = InstanceState::advance(key, map.get(&encoded), expected, change)?;
        map.insert(encoded, next.clone());
        Ok(next)
    }
}

#[async_trait]
impl InstanceIndex for MemoryStore {
    async fn instance_keys(&self, range: &InstanceRange) -> Result<Vec<String>> {
        let (lower, upper) = range.bounds();
        let map = self.instances.lock().map_err(|_| Error::Storage)?;
        Ok(map
            .range::<str, _>((Excluded(lower), Excluded(upper)))
            .take(range.fetch_count())
            .map(|(key, _)| key.clone())
            .collect())
    }
}

#[async_trait]
impl FactStore for MemoryStore {
    async fn load_fact(&self, key: &MemoryKey) -> Result<Option<Vec<u8>>> {
        let map = self.facts.lock().map_err(|_| Error::Storage)?;
        Ok(map.get(key).cloned())
    }

    async fn commit_fact(&self, change: MemoryChange) -> Result<()> {
        let key = change.key().clone();
        let mut map = self.facts.lock().map_err(|_| Error::Storage)?;
        let next = change.apply(map.get(&key).map(Vec::as_slice))?;
        map.insert(key, next);
        Ok(())
    }
}

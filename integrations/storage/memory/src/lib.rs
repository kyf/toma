//! Ephemeral store for an embedded host. Clones share one revision domain.
use async_trait::async_trait;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use toma_core::{Error, Result};
use toma_storage::{
    InstanceCommand, InstanceKey, InstanceState, InstanceStore, RunKey, RunState, RunStore,
    Transition,
};

#[derive(Clone, Default)]
pub struct MemoryStore {
    runs: Arc<Mutex<HashMap<RunKey, RunState>>>,
    instances: Arc<Mutex<HashMap<InstanceKey, InstanceState>>>,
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
impl InstanceStore for MemoryStore {
    async fn load_instance(&self, key: &InstanceKey) -> Result<Option<InstanceState>> {
        Ok(self
            .instances
            .lock()
            .map_err(|_| Error::Storage)?
            .get(key)
            .cloned())
    }
    async fn change_instance(
        &self,
        key: &InstanceKey,
        expected: u64,
        change: InstanceCommand,
    ) -> Result<InstanceState> {
        let mut map = self.instances.lock().map_err(|_| Error::Storage)?;
        let next = InstanceState::advance(key, map.get(key), expected, change)?;
        map.insert(key.clone(), next.clone());
        Ok(next)
    }
}

//! Ephemeral store for an embedded host. Clones share one revision domain.
use async_trait::async_trait;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use toma_core::{Error, Result};
use toma_storage::{RunKey, RunState, RunStore, Transition};

#[derive(Clone, Default)]
pub struct MemoryStore(Arc<Mutex<HashMap<RunKey, RunState>>>);

#[async_trait]
impl RunStore for MemoryStore {
    async fn load(&self, key: &RunKey) -> Result<Option<RunState>> {
        Ok(self.0.lock().map_err(|_| Error::Storage)?.get(key).cloned())
    }
    async fn commit(
        &self,
        key: &RunKey,
        expected: u64,
        transition: Transition,
    ) -> Result<RunState> {
        let mut map = self.0.lock().map_err(|_| Error::Storage)?;
        let next = RunState::advance(key, map.get(key), expected, transition)?;
        map.insert(key.clone(), next.clone());
        Ok(next)
    }
}

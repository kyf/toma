//! Saving a definition never saves a permission or a live runtime binding.
use super::{Agent, AgentDefinition, AgentTemplate, TemplateId};
use serde::{Deserialize, Serialize};
use toma_core::{Error, Result, Scope};
use toma_storage::{TemplateBytes, TemplateStore};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest<D> {
    format: u8,
    id: TemplateId,
    definition: D,
    children: Vec<TemplateId>,
}

impl AgentTemplate {
    /// Persist a declarative ToolLoop template. Arbitrary Rust strategies cannot
    /// be reconstructed from data and must not silently fall back to ToolLoop.
    pub async fn pin(&self, store: &dyn TemplateStore) -> Result<()> {
        store.pin_template(&self.id, self.manifest()?).await
    }

    pub(super) fn manifest(&self) -> Result<TemplateBytes> {
        if self.agent.strategy.is_some() {
            return Err(Error::Config("custom strategy cannot be pinned".into()));
        }
        let mut children = self.children.iter().cloned().collect::<Vec<_>>();
        children.sort_unstable();
        let manifest = Manifest {
            format: 1,
            id: self.id.clone(),
            definition: self.agent.definition(),
            children,
        };
        let bytes = serde_json::to_vec(&manifest).map_err(|_| Error::InvalidInput)?;
        TemplateBytes::new(bytes)
    }

    /// Load one exact version. The host must approve the full definition and
    /// child list, then supply a fresh live authorizer. Neither callback is
    /// recovered from the database. The caller must register actual bindings.
    pub async fn restore(
        store: &dyn TemplateStore,
        id: &TemplateId,
        accept: impl FnOnce(&AgentDefinition, &[TemplateId]) -> bool,
        allowed: impl Fn(&Scope, Option<&TemplateId>) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        id.validate()?;
        let bytes = store.load_template(id).await?.ok_or(Error::Denied)?;
        let manifest: Manifest<AgentDefinition> =
            serde_json::from_slice(bytes.bytes()).map_err(|_| Error::Storage)?;
        if manifest.format != 1
            || manifest.id != *id
            || manifest.definition.name != id.name
            || !manifest.children.is_sorted_by(|a, b| a < b)
            || serde_json::to_vec(&manifest).map_err(|_| Error::Storage)? != bytes.bytes()
        {
            return Err(Error::Storage);
        }
        let agent = Agent::from_definition(manifest.definition).map_err(|_| Error::Storage)?;
        let mut template = Self::new(agent, &id.version, allowed).map_err(|_| Error::Storage)?;
        for child in &manifest.children {
            template = template
                .allow_child(&child.name, &child.version)
                .map_err(|_| Error::Storage)?;
        }
        if !accept(template.agent.definition(), &manifest.children) {
            return Err(Error::Denied);
        }
        Ok(template)
    }
}

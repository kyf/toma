//! Saving a definition never saves a permission or a live runtime binding.
use super::{Agent, AgentDefinition, AgentTemplate, TemplateId};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use toma_core::{Error, Result, Scope};
use toma_storage::{TemplateBytes, TemplateStore};
use toma_workflow::Workflow;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest<D, W> {
    format: u8,
    id: TemplateId,
    definition: D,
    children: Vec<TemplateId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow: Option<W>,
}

impl AgentTemplate {
    /// Bind an immutable plan explicitly. Never replace a custom strategy or
    /// admit a tool that is only available through the approval path.
    pub fn with_workflow(mut self, workflow: Workflow) -> Result<Self> {
        if self.agent.strategy.is_some() {
            return Err(Error::Config("template already has a strategy".into()));
        }
        let def = self.agent.definition();
        if !workflow.tools_allowed(|name| {
            def.tools
                .iter()
                .chain(&def.isolated_tools)
                .any(|t| t == name)
        }) {
            return Err(Error::Denied);
        }
        if workflow
            .write_tools()
            .iter()
            .any(|name| !def.write_tools.iter().any(|t| t == name))
        {
            return Err(Error::Denied);
        }
        let plan = Arc::new(workflow);
        self.agent.strategy = Some(plan.clone());
        self.workflow = Some(plan);
        Ok(self)
    }

    /// Persist a declarative ToolLoop or explicitly bound Workflow template.
    /// Arbitrary Rust strategies cannot silently fall back to ToolLoop.
    pub async fn pin(&self, store: &dyn TemplateStore) -> Result<()> {
        let bytes = self.pinned_bytes()?;
        if self.workflow.is_some() {
            // Check the serialized plan with the same decoder used on restore.
            parse(&bytes).map_err(|_| Error::InvalidInput)?;
        }
        store.pin_template(&self.id, bytes).await
    }

    /// Only the default strategy can bind a ToolLoop checkpoint.
    pub(super) fn loop_manifest(&self) -> Result<TemplateBytes> {
        if self.agent.strategy.is_some() {
            return Err(Error::Config("action checkpoints require ToolLoop".into()));
        }
        self.pinned_bytes()
    }

    pub(super) fn workflow_manifest(&self) -> Result<TemplateBytes> {
        let workflow = self
            .workflow
            .as_ref()
            .ok_or_else(|| Error::Config("expected an explicitly bound workflow".into()))?;
        let names = workflow.write_tools();
        if self
            .agent
            .definition()
            .write_tools
            .iter()
            .any(|t| !names.contains(&t.as_str()))
        {
            return Err(Error::Config("undeclared workflow write node".into()));
        }
        self.pinned_bytes()
    }

    fn pinned_bytes(&self) -> Result<TemplateBytes> {
        if self.agent.strategy.is_some() && self.workflow.is_none() {
            return Err(Error::Config("custom strategy cannot be pinned".into()));
        }
        let mut children = self.children.iter().cloned().collect::<Vec<_>>();
        children.sort_unstable();
        let manifest = Manifest {
            format: if self.workflow.is_some() { 2 } else { 1 },
            id: self.id.clone(),
            definition: self.agent.definition(),
            children,
            workflow: self.workflow.as_deref(),
        };
        let bytes = serde_json::to_vec(&manifest).map_err(|_| Error::InvalidInput)?;
        TemplateBytes::new(bytes)
    }

    /// Load one exact ToolLoop version. The host must approve the full definition
    /// and child list, then supply a fresh live authorizer.
    pub async fn restore(
        store: &dyn TemplateStore,
        id: &TemplateId,
        accept: impl FnOnce(&AgentDefinition, &[TemplateId]) -> bool,
        allowed: impl Fn(&Scope, Option<&TemplateId>) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::restore_bound(store, id, None, accept, allowed).await
    }

    /// Restore a template only if the entire host-supplied plan matches the
    /// pinned bytes. No stored workflow instructions are executed as code.
    pub async fn restore_workflow(
        store: &dyn TemplateStore,
        id: &TemplateId,
        expected: Workflow,
        accept: impl FnOnce(&AgentDefinition, &[TemplateId]) -> bool,
        allowed: impl Fn(&Scope, Option<&TemplateId>) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::restore_bound(store, id, Some(expected), accept, allowed).await
    }

    async fn restore_bound(
        store: &dyn TemplateStore,
        id: &TemplateId,
        expected: Option<Workflow>,
        accept: impl FnOnce(&AgentDefinition, &[TemplateId]) -> bool,
        allowed: impl Fn(&Scope, Option<&TemplateId>) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        id.validate()?;
        let bytes = store.load_template(id).await?.ok_or(Error::Denied)?;
        let manifest = parse(&bytes)?;
        if !matches!(
            (manifest.format, manifest.workflow.is_some()),
            (1, false) | (2, true)
        ) || manifest.id != *id
            || manifest.definition.name != id.name
            || !manifest.children.is_sorted_by(|a, b| a < b)
        {
            return Err(Error::Storage);
        }
        if expected.is_some() != manifest.workflow.is_some() {
            return Err(Error::Denied);
        }
        let agent = Agent::from_definition(manifest.definition).map_err(|_| Error::Storage)?;
        let mut template = Self::new(agent, &id.version, allowed).map_err(|_| Error::Storage)?;
        for child in &manifest.children {
            template = template
                .allow_child(&child.name, &child.version)
                .map_err(|_| Error::Storage)?;
        }
        if let Some(plan) = expected {
            template = template.with_workflow(plan)?;
        }
        // Rebuild every byte from the validated definition, sorted edges and
        // trusted plan. This also rejects unknown or omitted default fields.
        if template.pinned_bytes()? != bytes {
            return Err(if manifest.format == 1 {
                Error::Storage
            } else {
                Error::Denied
            });
        }
        if !accept(template.agent.definition(), &manifest.children) {
            return Err(Error::Denied);
        }
        Ok(template)
    }
}

// Require valid JSON, but never deserialize stored steps into an executable strategy.
fn parse(bytes: &TemplateBytes) -> Result<Manifest<AgentDefinition, serde::de::IgnoredAny>> {
    serde_json::from_slice(bytes.bytes()).map_err(|_| Error::Storage)
}

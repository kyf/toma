use crate::{ModelBudget, TokenBudget};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Arc};
use toma_core::{Error, Result};
use toma_engine::{Strategy, ToolLoop};

fn default_model() -> String {
    "default".into()
}
fn default_steps() -> u32 {
    20
}
fn default_timeout() -> u64 {
    30_000
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentDefinition {
    pub name: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub isolated_tools: Vec<String>,
    #[serde(default)]
    pub write_tools: Vec<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default = "default_steps")]
    pub max_steps: u32,
    #[serde(default)]
    pub max_context_bytes: Option<usize>,
    #[serde(default)]
    pub token_budget: Option<TokenBudget>,
    #[serde(default)]
    pub run_budget: Option<ModelBudget>,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
}
impl AgentDefinition {
    fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty()
            || self.model.trim().is_empty()
            || self.output.as_ref().is_some_and(|s| s.trim().is_empty())
            || self.max_context_bytes == Some(0)
            || !(1..=10_000).contains(&self.max_steps)
            || !(1..=86_400_000).contains(&self.timeout_ms)
        {
            return Err(Error::Config("invalid identity or limits".into()));
        }
        if let Some(budget) = self.token_budget {
            budget.validate()?;
        }
        let mut names = HashSet::new();
        for name in self
            .tools
            .iter()
            .chain(&self.isolated_tools)
            .chain(&self.write_tools)
        {
            if name.trim().is_empty() || !names.insert(name) {
                return Err(Error::Config("empty or duplicate tool".into()));
            }
        }
        names.clear();
        for name in &self.skills {
            if name.trim().is_empty() || !names.insert(name) {
                return Err(Error::Config("empty or duplicate skill".into()));
            }
        }
        Ok(())
    }
}

pub struct Agent {
    pub(crate) definition: AgentDefinition,
    pub(crate) strategy: Option<Arc<dyn Strategy>>,
}
impl Agent {
    pub fn builder(name: impl Into<String>) -> AgentBuilder {
        AgentBuilder(Self {
            definition: AgentDefinition {
                name: name.into(),
                model: default_model(),
                instructions: String::new(),
                output: None,
                tools: vec![],
                isolated_tools: vec![],
                write_tools: vec![],
                skills: vec![],
                max_steps: default_steps(),
                max_context_bytes: None,
                token_budget: None,
                run_budget: None,
                timeout_ms: default_timeout(),
            },
            strategy: None,
        })
    }
    pub fn from_toml(input: &str) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Document {
            agent: AgentDefinition,
        }
        let doc: Document =
            toml::from_str(input).map_err(|_| Error::Config("invalid agent TOML".into()))?;
        Self::from_definition(doc.agent)
    }
    pub(crate) fn from_definition(definition: AgentDefinition) -> Result<Self> {
        AgentBuilder(Self {
            definition,
            strategy: None,
        })
        .build()
    }
    pub(crate) fn strategy(&self) -> &dyn Strategy {
        self.strategy.as_deref().unwrap_or(&ToolLoop)
    }
    pub fn definition(&self) -> &AgentDefinition {
        &self.definition
    }
}
#[must_use]
pub struct AgentBuilder(Agent);
impl AgentBuilder {
    pub fn instructions(mut self, value: impl Into<String>) -> Self {
        self.0.definition.instructions = value.into();
        self
    }
    pub fn model(mut self, value: impl Into<String>) -> Self {
        self.0.definition.model = value.into();
        self
    }
    pub fn tool(mut self, value: impl Into<String>) -> Self {
        self.0.definition.tools.push(value.into());
        self
    }
    pub fn isolated_tool(mut self, value: impl Into<String>) -> Self {
        self.0.definition.isolated_tools.push(value.into());
        self
    }
    /// Explicitly admit a host-supplied durable write, never a direct model call.
    pub fn write_tool(mut self, value: impl Into<String>) -> Self {
        self.0.definition.write_tools.push(value.into());
        self
    }
    pub fn skill(mut self, value: impl Into<String>) -> Self {
        self.0.definition.skills.push(value.into());
        self
    }
    pub fn output(mut self, name: impl Into<String>) -> Self {
        self.0.definition.output = Some(name.into());
        self
    }
    /// Bound each model request using Toma's compact JSON measurement.
    pub fn max_context_bytes(mut self, bytes: usize) -> Self {
        self.0.definition.max_context_bytes = Some(bytes);
        self
    }
    /// Require a model-specific counter and optionally tighten its host limits.
    pub fn token_budget(mut self, window: usize, reserve_output: usize) -> Self {
        self.0.definition.token_budget = Some(TokenBudget {
            window,
            reserve_output,
        });
        self
    }
    /// Limit cumulative model reservations in one run. Requires a host meter.
    pub fn run_budget(mut self, tokens: u64, cost_units: u64) -> Self {
        self.0.definition.run_budget = Some(ModelBudget { tokens, cost_units });
        self
    }
    pub fn max_steps(mut self, value: u32) -> Self {
        self.0.definition.max_steps = value;
        self
    }
    pub fn timeout_ms(mut self, value: u64) -> Self {
        self.0.definition.timeout_ms = value;
        self
    }
    pub fn strategy(mut self, value: impl Strategy + 'static) -> Self {
        self.0.strategy = Some(Arc::new(value));
        self
    }
    pub fn build(self) -> Result<Agent> {
        self.0.definition.validate()?;
        Ok(self.0)
    }
}

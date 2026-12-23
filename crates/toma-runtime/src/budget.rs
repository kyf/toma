//! Intersect per-model host limits with optional agent constraints.
use crate::{AgentDefinition, Journal, Runtime};
use serde::Deserialize;
use toma_core::{Error, EventKind, Result, ToolSpec, Turn};
use toma_model::{ModelProvider, ModelRequest, StreamSupport};

/// The reserve reduces the input allowance. It does not cap generated output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenBudget {
    pub window: usize,
    pub reserve_output: usize,
}

impl TokenBudget {
    pub(crate) fn validate(self) -> Result<()> {
        if self.reserve_output == 0 || self.reserve_output >= self.window {
            return Err(Error::Config("invalid token budget".into()));
        }
        Ok(())
    }
    fn tighten(self, requested: Option<Self>) -> Self {
        let other = requested.unwrap_or(self);
        Self {
            window: self.window.min(other.window),
            reserve_output: self.reserve_output.max(other.reserve_output),
        }
    }
}

struct Counter {
    budget: TokenBudget,
    estimate: Box<dyn Fn(ModelRequest<'_>) -> Result<usize> + Send + Sync>,
}

impl Runtime {
    /// Set an always-on input budget for a registered model alias.
    ///
    /// Use a trusted, local, deterministic estimator that accounts for the complete
    /// request including roles, message framing and tools. Prepending a historical
    /// exchange must never decrease the estimate. Do not log request contents.
    pub fn token_counter(
        mut self,
        name: &str,
        window: usize,
        reserve_output: usize,
        estimate: impl Fn(ModelRequest<'_>) -> Result<usize> + Send + Sync + 'static,
    ) -> Result<Self> {
        let binding = self
            .models
            .get_mut(name)
            .ok_or_else(|| Error::Unknown(name.into()))?;
        if binding.counter.is_some() {
            return Err(Error::Config("duplicate token counter".into()));
        }
        let budget = TokenBudget {
            window,
            reserve_output,
        };
        budget.validate()?;
        binding.counter = Some(Counter {
            budget,
            estimate: Box::new(estimate),
        });
        Ok(self)
    }
}

pub(super) struct ModelBinding {
    pub provider: Box<dyn ModelProvider>,
    counter: Option<Counter>,
}

impl ModelBinding {
    pub fn new(provider: impl ModelProvider + 'static) -> Self {
        Self {
            provider: Box::new(provider),
            counter: None,
        }
    }

    pub fn request<'a>(
        &self,
        def: &AgentDefinition,
        instructions: &'a str,
        tools: &'a [ToolSpec],
        history: &'a [Turn],
        journal: &mut Journal<'_>,
    ) -> Result<ModelRequest<'a>> {
        if !tools.is_empty() && !self.provider.capabilities().tool_calling {
            return Err(Error::UnsupportedModel);
        }
        if journal.previews.is_some() {
            match self.provider.stream_support() {
                StreamSupport::Unsupported => return Err(Error::UnsupportedModel),
                StreamSupport::Text if !tools.is_empty() => return Err(Error::UnsupportedModel),
                _ => {}
            }
        }
        let byte_limit = def.max_context_bytes.unwrap_or(usize::MAX);
        let selected = if let Some(counter) = &self.counter {
            let mut budget = counter.budget.tighten(def.token_budget);
            if let Some(limit) = self.provider.max_output_tokens() {
                budget.reserve_output = budget.reserve_output.max(limit.get() as usize);
            }
            let input_limit = budget
                .window
                .checked_sub(budget.reserve_output)
                .filter(|limit| *limit > 0)
                .ok_or(Error::ContextLimit)?;
            let (selected, input) = toma_context::fit_tokens(
                instructions,
                tools,
                history,
                byte_limit,
                input_limit,
                |turns| {
                    (counter.estimate)(ModelRequest {
                        instructions,
                        tools,
                        history: turns,
                    })
                },
            )?;
            journal.record(EventKind::TokensEstimated {
                input,
                window: budget.window,
                reserve_output: budget.reserve_output,
            });
            selected
        } else if def.token_budget.is_some() {
            return Err(Error::UnsupportedModel);
        } else if def.max_context_bytes.is_some() {
            toma_context::fit(instructions, tools, history, byte_limit)?
        } else {
            return Ok(ModelRequest {
                instructions,
                tools,
                history,
            });
        };
        if selected.dropped_pairs > 0 {
            journal.record(EventKind::ContextTrimmed {
                dropped_pairs: selected.dropped_pairs,
                bytes: selected.bytes,
            });
        }
        Ok(ModelRequest {
            instructions,
            tools,
            history: selected.turns,
        })
    }
}

//! Intersect per-model host limits with optional agent constraints.
use crate::{
    AgentDefinition, Journal, Runtime,
    meter::{Meter, Reservation},
};
use serde::{Deserialize, Serialize};
use toma_core::{Error, EventKind, Result, Scope, ToolSpec, Turn};
use toma_model::{ModelProvider, ModelRequest, StreamSupport};

/// The reserve reduces the input allowance. It does not cap generated output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Restrict one registered deployment before estimation and reservation.
    pub fn model_profile(mut self, name: &str, profile: toma_model::ModelProfile) -> Result<Self> {
        let binding = self
            .models
            .get_mut(name)
            .ok_or_else(|| Error::Unknown(name.into()))?;
        if binding.profile.is_some() {
            return Err(Error::Config("duplicate model profile".into()));
        }
        binding.profile = Some(profile);
        Ok(self)
    }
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
    pub(super) profile: Option<toma_model::ModelProfile>,
    counter: Option<Counter>,
    meter: Option<Meter>,
}

impl ModelBinding {
    pub fn new(provider: impl ModelProvider + 'static) -> Self {
        Self {
            provider: Box::new(provider),
            profile: None,
            counter: None,
            meter: None,
        }
    }

    pub(super) fn set_meter(&mut self, meter: Meter) -> Result<()> {
        if self.meter.is_some() {
            return Err(Error::Config("duplicate model meter".into()));
        }
        if self.counter.is_none() || self.provider.max_output_tokens().is_none() {
            return Err(Error::UnsupportedModel);
        }
        self.meter = Some(meter);
        Ok(())
    }

    pub(super) fn counter_budget(&self) -> Option<TokenBudget> {
        self.counter.as_ref().map(|c| c.budget)
    }

    pub(super) fn team_meter(
        &self,
    ) -> Result<(
        std::sync::Arc<dyn toma_storage::BudgetStore>,
        crate::TokenRates,
    )> {
        let meter = self.meter.as_ref().ok_or(Error::UnsupportedModel)?;
        Ok((meter.store()?, meter.stored_rates()?))
    }

    pub(super) fn stored_prices(&self) -> Result<Option<(crate::TokenRates, u32)>> {
        self.meter
            .as_ref()
            .map(|m| {
                let cap = self
                    .provider
                    .max_output_tokens()
                    .ok_or(Error::UnsupportedModel)?;
                Ok((m.stored_rates()?, cap.get()))
            })
            .transpose()
    }

    pub fn request<'a>(
        &self,
        def: &AgentDefinition,
        scope: &Scope,
        instructions: &'a str,
        tools: &'a [ToolSpec],
        history: &'a [Turn],
        journal: &mut Journal<'_>,
    ) -> Result<(ModelRequest<'a>, Option<Reservation>)> {
        if let Some(profile) = &self.profile {
            profile.validate(history, !tools.is_empty(), journal.previews.is_some())?;
        }
        if def.run_budget.is_some() && self.meter.is_none() {
            return Err(Error::UnsupportedModel);
        }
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
        let mut reservation = None;
        let selected = if let Some(counter) = &self.counter {
            let mut budget = counter.budget.tighten(def.token_budget);
            let cap = self.provider.max_output_tokens();
            if let Some(limit) = cap {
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
            if let Some(meter) = &self.meter {
                reservation = Some(meter.prepare(
                    scope,
                    &def.model,
                    journal,
                    input,
                    cap.ok_or(Error::UnsupportedModel)?,
                )?);
            }
            selected
        } else if def.token_budget.is_some() {
            return Err(Error::UnsupportedModel);
        } else if def.max_context_bytes.is_some() {
            toma_context::fit(instructions, tools, history, byte_limit)?
        } else {
            return Ok((
                ModelRequest {
                    instructions,
                    tools,
                    history,
                },
                None,
            ));
        };
        if selected.dropped_pairs > 0 {
            journal.record(EventKind::ContextTrimmed {
                dropped_pairs: selected.dropped_pairs,
                bytes: selected.bytes,
            });
        }
        Ok((
            ModelRequest {
                instructions,
                tools,
                history: selected.turns,
            },
            reservation,
        ))
    }
}

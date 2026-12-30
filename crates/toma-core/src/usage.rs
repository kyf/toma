//! Provider observations are separate from estimates and settlement evidence.
use crate::{Error, EventKind, Result, RunReport};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    /// Included in input. Missing detail is unknown.
    pub cached_input: Option<u64>,
    /// Included in output.
    pub reasoning_output: Option<u64>,
}
impl TokenUsage {
    pub fn total(self) -> Result<u64> {
        if self.cached_input.is_some_and(|n| n > self.input)
            || self.reasoning_output.is_some_and(|n| n > self.output)
        {
            return Err(Error::Protocol);
        }
        self.input.checked_add(self.output).ok_or(Error::Protocol)
    }
    pub fn checked_add(self, other: Self) -> Result<Self> {
        self.total()?
            .checked_add(other.total()?)
            .ok_or(Error::Protocol)?;
        Ok(Self {
            input: self.input + other.input,
            output: self.output + other.output,
            cached_input: self
                .cached_input
                .zip(other.cached_input)
                .map(|(a, b)| a + b),
            reasoning_output: self
                .reasoning_output
                .zip(other.reasoning_output)
                .map(|(a, b)| a + b),
        })
    }
}
impl RunReport {
    /// Sum observed, completed calls only if all supplied counters. Never settle
    /// reservations from this sum. An interrupted request may still cost money.
    pub fn token_usage(&self) -> Result<Option<TokenUsage>> {
        let mut total: Option<TokenUsage> = None;
        let mut pending = None;
        for e in &self.events {
            match e.kind {
                EventKind::TokensReported(u) => {
                    u.total()?;
                    if pending.replace((e.step, u)).is_some() {
                        return Err(Error::Protocol);
                    }
                }
                EventKind::ModelFinished => {
                    let Some((step, u)) = pending.take() else {
                        return Ok(None);
                    };
                    if step != e.step {
                        return Err(Error::Protocol);
                    }
                    total = Some(match total {
                        Some(old) => old.checked_add(u)?,
                        None => u,
                    });
                }
                _ => {}
            }
        }
        if pending.is_some() {
            return Err(Error::Protocol);
        }
        Ok(total)
    }
}

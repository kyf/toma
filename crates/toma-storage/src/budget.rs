//! Bounded, create-only accounts for a host-defined budget period.
//! A reservation grants one dispatch only to the caller that first records it.
use crate::{InstanceKey, MAX_CHECKPOINT_BYTES, valid};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use toma_core::{Error, Result, Scope};

pub const MAX_MODEL_RESERVATIONS: usize = 1024;

/// Total tokens and host-defined integer cost units. Zero permits no spending
/// in the corresponding dimension.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelBudget {
    pub tokens: u64,
    pub cost_units: u64,
}

impl ModelBudget {
    pub fn after(self, amount: Self) -> Result<Self> {
        Ok(Self {
            tokens: self
                .tokens
                .checked_sub(amount.tokens)
                .ok_or(Error::BudgetExceeded)?,
            cost_units: self
                .cost_units
                .checked_sub(amount.cost_units)
                .ok_or(Error::BudgetExceeded)?,
        })
    }
}

/// Each rate is the price of one token in the same fixed unit as ModelBudget.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenRates {
    pub input: u64,
    pub output: u64,
}

impl TokenRates {
    pub fn quote(self, input: u64, output_cap: u32) -> Result<ModelBudget> {
        if input == 0 || output_cap == 0 {
            return Err(Error::InvalidInput);
        }
        let output = u64::from(output_cap);
        let cost_units = input
            .checked_mul(self.input)
            .and_then(|a| output.checked_mul(self.output)?.checked_add(a))
            .ok_or(Error::BudgetExceeded)?;
        let tokens = input.checked_add(output).ok_or(Error::BudgetExceeded)?;
        Ok(ModelBudget { tokens, cost_units })
    }
}

/// The host assigns a stable account ID within one authenticated scope.
/// Reuse the scope-key encoding, but keep the key types and storage separate.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct BudgetKey(InstanceKey);

impl BudgetKey {
    pub fn new(scope: Scope, account: &str) -> Result<Self> {
        InstanceKey::new(scope, account).map(Self)
    }
    pub fn scope(&self) -> &Scope {
        self.0.scope()
    }
    pub fn encoded(&self) -> Result<String> {
        self.0.encoded()
    }
}

/// Metadata for a single attempted model dispatch. Identifiers are private.
/// No prompt, tool data or model reply is retained here.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelReservation {
    pub id: String,
    pub model: String,
    pub input: u64,
    pub output_cap: u32,
    pub rates: TokenRates,
}

impl ModelReservation {
    pub fn amount(&self) -> Result<ModelBudget> {
        if !valid(&self.id) || !valid(&self.model) {
            return Err(Error::InvalidInput);
        }
        self.rates.quote(self.input, self.output_cap)
    }
}

pub enum BudgetChange {
    Open(ModelBudget),
    Reserve(ModelReservation),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u8,
    key: String,
    initial: ModelBudget,
    remaining: ModelBudget,
    reservations: Vec<ModelReservation>,
}

/// A single bounded ledger. Check the saved balance against all reservations
/// on decode, so a lost entry alone cannot silently restore spending capacity.
#[derive(Clone)]
pub struct BudgetState {
    record: Record,
}

impl BudgetState {
    pub fn initial(&self) -> ModelBudget {
        self.record.initial
    }
    pub fn remaining(&self) -> ModelBudget {
        self.record.remaining
    }
    pub fn reservations(&self) -> &[ModelReservation] {
        &self.record.reservations
    }
    pub fn find(&self, id: &str) -> Option<&ModelReservation> {
        self.reservations().iter().find(|r| r.id == id)
    }

    /// Apply to a private copy. Adapters must serialize this with the write.
    pub fn advance(key: &BudgetKey, current: Option<Self>, change: BudgetChange) -> Result<Self> {
        let encoded = key.encoded()?;
        match (current, change) {
            (None, BudgetChange::Open(initial)) => Ok(Self {
                record: Record {
                    format: 1,
                    key: encoded,
                    initial,
                    remaining: initial,
                    reservations: vec![],
                },
            }),
            (None, BudgetChange::Reserve(_)) => Err(Error::Denied),
            (Some(_), BudgetChange::Open(_)) => Err(Error::Conflict),
            (Some(mut state), BudgetChange::Reserve(item)) => {
                if state.record.key != encoded {
                    return Err(Error::Storage);
                }
                if state.find(&item.id).is_some() {
                    return Err(Error::Conflict);
                }
                if state.reservations().len() >= MAX_MODEL_RESERVATIONS {
                    return Err(Error::BudgetCapacity);
                }
                state.record.remaining = state.remaining().after(item.amount()?)?;
                state.record.reservations.push(item);
                Ok(state)
            }
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(&self.record).map_err(|_| Error::Storage)?;
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(Error::BudgetCapacity);
        }
        Ok(bytes)
    }
    pub fn decode(key: &BudgetKey, bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(Error::Storage);
        }
        let record: Record = serde_json::from_slice(bytes).map_err(|_| Error::Storage)?;
        if record.format != 1
            || record.key != key.encoded()?
            || record.reservations.len() > MAX_MODEL_RESERVATIONS
        {
            return Err(Error::Storage);
        }
        let mut remaining = record.initial;
        let mut ids = HashSet::new();
        for item in &record.reservations {
            if !ids.insert(&item.id) {
                return Err(Error::Storage);
            }
            remaining = item
                .amount()
                .and_then(|amount| remaining.after(amount))
                .map_err(|_| Error::Storage)?;
        }
        if remaining != record.remaining {
            return Err(Error::Storage);
        }
        Ok(Self { record })
    }
}

/// Only trusted host code opens accounts. A duplicate ID always conflicts,
/// even when the amount matches. After an interrupted commit inspect the
/// ledger instead of replaying the model call or resetting the account.
#[async_trait]
pub trait BudgetStore: Send + Sync {
    async fn load_budget(&self, key: &BudgetKey) -> Result<Option<BudgetState>>;
    async fn change_budget(&self, key: &BudgetKey, change: BudgetChange) -> Result<()>;
}

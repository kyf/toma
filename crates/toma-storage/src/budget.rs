//! Bounded, create-only accounts for a host-defined budget period.
//! A reservation grants one dispatch only to the caller that first records it.
mod team;
use crate::{InstanceKey, MAX_CHECKPOINT_BYTES, valid};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU64,
};
pub use team::{TaskChange, TaskPhase, TaskReceipt, TaskUpdate, TeamLedger, TeamLimits};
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
        self.charge(input, u64::from(output_cap))
    }

    fn charge(self, input: u64, output: u64) -> Result<ModelBudget> {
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

/// Verified by the host, never by the model. Use an opaque, account-unique
/// reference to the external evidence. Do not store the raw provider receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelUsage {
    pub evidence: NonZeroU64,
    pub input: u64,
    pub output: u64,
}

impl ModelUsage {
    pub fn new(evidence: u64, input: u64, output: u64) -> Result<Self> {
        Ok(Self {
            evidence: NonZeroU64::new(evidence).ok_or(Error::InvalidInput)?,
            input,
            output,
        })
    }

    /// Cost in the original host units. A confirmed zero is distinct from
    /// missing evidence, which must leave the reservation unreconciled.
    pub fn amount(self, rates: TokenRates) -> Result<ModelBudget> {
        rates.charge(self.input, self.output)
    }
}

/// Construct only through BudgetState::reconcile. The comparison protects
/// against applying a review to a different account or reservation.
pub struct UsageReview {
    key: String,
    reservation: ModelReservation,
    usage: ModelUsage,
}

pub enum BudgetChange {
    Open(ModelBudget),
    OpenTeam(ModelBudget, TeamLimits),
    Task(Box<TaskChange>),
    Reserve(ModelReservation),
    Reconcile(UsageReview),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UsageEntry {
    reservation_id: String,
    usage: ModelUsage,
    actual: ModelBudget,
}

// A saturated balance alone cannot distinguish exact exhaustion from an
// overrun or detect a missing review whose usage was below the hold.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UsageSummary {
    count: usize,
    overdrawn: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u8,
    key: String,
    initial: ModelBudget,
    remaining: ModelBudget,
    reservations: Vec<ModelReservation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    team: Option<TeamLedger>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    usage: Vec<UsageEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<UsageSummary>,
}

/// A single bounded ledger. Check the saved balance against all reservations
/// on decode, so a lost entry alone cannot silently restore spending capacity.
#[derive(Clone)]
pub struct BudgetState {
    record: Record,
}

impl BudgetState {
    pub fn team(&self) -> Option<&TeamLedger> {
        self.record.team.as_ref()
    }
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

    pub fn usage(&self, id: &str) -> Option<ModelUsage> {
        self.record
            .usage
            .iter()
            .find(|line| line.reservation_id == id)
            .map(|line| line.usage)
    }

    /// Any overrun blocks all new reservations, including zero-rate ones.
    pub fn overdrawn(&self) -> bool {
        self.record.summary.is_some_and(|summary| summary.overdrawn)
    }

    /// After verifying external evidence for this exact dispatch, construct a
    /// change for BudgetStore::change_budget. This never grants a dispatch.
    pub fn reconcile(&self, id: &str, usage: ModelUsage) -> Result<BudgetChange> {
        let reservation = self.find(id).ok_or(Error::Denied)?;
        usage.amount(reservation.rates)?;
        Ok(BudgetChange::Reconcile(UsageReview {
            key: self.record.key.clone(),
            reservation: reservation.clone(),
            usage,
        }))
    }

    fn apply_review(&mut self, review: UsageReview) -> Result<()> {
        let item = review.reservation;
        if review.key != self.record.key || self.find(&item.id) != Some(&item) {
            return Err(Error::Denied);
        }
        if let Some(saved) = self.usage(&item.id) {
            return if saved == review.usage {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        if self
            .record
            .usage
            .iter()
            .any(|line| line.usage.evidence == review.usage.evidence)
        {
            return Err(Error::Conflict);
        }
        let actual = review.usage.amount(item.rates)?;
        let excess = debit_excess(&mut self.record.remaining, item.amount()?, actual);
        self.record.summary = Some(UsageSummary {
            count: self.record.usage.len() + 1,
            overdrawn: self.overdrawn() || excess,
        });
        self.record.usage.push(UsageEntry {
            reservation_id: item.id,
            usage: review.usage,
            actual,
        });
        self.record.format = if self.record.team.is_some() { 3 } else { 2 };
        Ok(())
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
                    team: None,
                    usage: vec![],
                    summary: None,
                },
            }),
            (None, BudgetChange::OpenTeam(initial, limits)) => {
                let mut state = Self::advance(key, None, BudgetChange::Open(initial))?;
                state.record.team = Some(TeamLedger::open(limits)?);
                state.record.format = 3;
                Ok(state)
            }
            (None, _) => Err(Error::Denied),
            (Some(state), _) if state.record.key != encoded => Err(Error::Storage),
            (Some(mut state), BudgetChange::Reconcile(review)) => {
                state.apply_review(review)?;
                Ok(state)
            }
            (Some(_), BudgetChange::Open(_) | BudgetChange::OpenTeam(..)) => Err(Error::Conflict),
            (Some(mut state), BudgetChange::Task(command)) => {
                let team = state.record.team.as_mut().ok_or(Error::Denied)?;
                if let Some(item) = team.apply(key, *command)? {
                    state.reserve(item)?;
                }
                Ok(state)
            }
            (Some(mut state), BudgetChange::Reserve(item)) => {
                if state.record.team.is_some() {
                    return Err(Error::Denied);
                }
                state.reserve(item)?;
                Ok(state)
            }
        }
    }

    fn reserve(&mut self, item: ModelReservation) -> Result<()> {
        if self.find(&item.id).is_some() {
            return Err(Error::Conflict);
        }
        if self.overdrawn() {
            return Err(Error::BudgetExceeded);
        }
        let limit = if self.team().is_some() {
            team::MAX_TEAM_RESERVATIONS
        } else {
            MAX_MODEL_RESERVATIONS
        };
        if self.reservations().len() >= limit {
            return Err(Error::BudgetCapacity);
        }
        self.record.remaining = self.remaining().after(item.amount()?)?;
        self.record.reservations.push(item);
        Ok(())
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
        let format = if let Some(team) = &record.team {
            team.validate(&record.reservations)
                .map_err(|_| Error::Storage)?;
            3
        } else if record.usage.is_empty() {
            1
        } else {
            2
        };
        if record.format != format
            || record.usage.len() > record.reservations.len()
            || record.key != key.encoded()?
            || record.reservations.len() > MAX_MODEL_RESERVATIONS
        {
            return Err(Error::Storage);
        }
        let mut remaining = record.initial;
        let mut by_id = HashMap::new();
        for item in &record.reservations {
            if by_id.insert(&item.id, item).is_some() {
                return Err(Error::Storage);
            }
            remaining = item
                .amount()
                .and_then(|amount| remaining.after(amount))
                .map_err(|_| Error::Storage)?;
        }
        let mut evidence = HashSet::new();
        let mut overdrawn = false;
        for line in &record.usage {
            let item = by_id.remove(&line.reservation_id).ok_or(Error::Storage)?;
            if !evidence.insert(line.usage.evidence)
                || line.usage.amount(item.rates).map_err(|_| Error::Storage)? != line.actual
            {
                return Err(Error::Storage);
            }
            overdrawn |= debit_excess(
                &mut remaining,
                item.amount().map_err(|_| Error::Storage)?,
                line.actual,
            );
        }
        let summary = (!record.usage.is_empty()).then_some(UsageSummary {
            count: record.usage.len(),
            overdrawn,
        });
        if remaining != record.remaining || summary != record.summary {
            return Err(Error::Storage);
        }
        Ok(Self { record })
    }
}

// Never release an existing reservation. Charge any additional usage in each
// dimension independently. Keep the evidence even if it exceeds the balance.
fn debit_excess(remaining: &mut ModelBudget, reserved: ModelBudget, actual: ModelBudget) -> bool {
    let tokens = actual.tokens.saturating_sub(reserved.tokens);
    let cost = actual.cost_units.saturating_sub(reserved.cost_units);
    let overdrawn = tokens > remaining.tokens || cost > remaining.cost_units;
    remaining.tokens = remaining.tokens.saturating_sub(tokens);
    remaining.cost_units = remaining.cost_units.saturating_sub(cost);
    overdrawn
}

/// Only trusted host code opens accounts and reviews usage. Duplicate reservations conflict,
/// even when the amount matches. After an interrupted commit inspect the
/// ledger instead of replaying the model call or resetting the account.
#[async_trait]
pub trait BudgetStore: Send + Sync {
    async fn load_budget(&self, key: &BudgetKey) -> Result<Option<BudgetState>>;
    async fn change_budget(&self, key: &BudgetKey, change: BudgetChange) -> Result<()>;
}

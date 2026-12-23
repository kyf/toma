//! Conservative model reservations, shared by an authenticated host scope.
use crate::Runtime;
use serde::Deserialize;
use std::sync::{Arc, Mutex};
use toma_core::{Error, EventKind, Result, Scope};

/// Total tokens and host-defined integer cost units. Zero permits no spending
/// in the corresponding dimension.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelBudget {
    pub tokens: u64,
    pub cost_units: u64,
}

impl ModelBudget {
    fn after(self, amount: Self) -> Result<Self> {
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenRates {
    pub input: u64,
    pub output: u64,
}

struct Account {
    owner: Scope,
    remaining: Mutex<ModelBudget>,
}

/// Clones share one in-memory balance. Retain the same account across calls.
/// A new account has a new balance; no cross-process settlement is implied.
#[derive(Clone)]
pub struct BudgetAccount(Arc<Account>);

impl BudgetAccount {
    pub fn new(owner: Scope, initial: ModelBudget) -> Result<Self> {
        toma_storage::InstanceKey::validate_scope(&owner)?;
        Ok(Self(Arc::new(Account {
            owner,
            remaining: Mutex::new(initial),
        })))
    }

    pub fn remaining(&self) -> Result<ModelBudget> {
        self.0
            .remaining
            .lock()
            .map(|v| *v)
            .map_err(|_| Error::Storage)
    }
}

type Resolve = dyn Fn(&Scope) -> Option<BudgetAccount> + Send + Sync;

pub(super) struct Meter {
    rates: TokenRates,
    resolve: Box<Resolve>,
}

impl Runtime {
    /// Meter every call via this model alias. Register a token counter first and
    /// use a provider with a declared output cap. Each request includes a user
    /// turn and must have a positive estimate. Resolve from a trusted account
    /// registry, never from a model or per-request allowance.
    pub fn model_meter(
        mut self,
        name: &str,
        rates: TokenRates,
        resolve: impl Fn(&Scope) -> Option<BudgetAccount> + Send + Sync + 'static,
    ) -> Result<Self> {
        let model = self
            .models
            .get_mut(name)
            .ok_or_else(|| Error::Unknown(name.into()))?;
        model.set_meter(Meter {
            rates,
            resolve: Box::new(resolve),
        })?;
        Ok(self)
    }
}

pub(super) struct Reservation {
    account: BudgetAccount,
    amount: ModelBudget,
    input: u64,
    output: u64,
}

impl Meter {
    pub(super) fn prepare(
        &self,
        scope: &Scope,
        input: usize,
        output: std::num::NonZeroU32,
    ) -> Result<Reservation> {
        if input == 0 {
            return Err(Error::InvalidInput);
        }
        let account = (self.resolve)(scope).ok_or(Error::Denied)?;
        if &account.0.owner != scope {
            return Err(Error::Denied);
        }
        let input = u64::try_from(input).map_err(|_| Error::BudgetExceeded)?;
        let output = u64::from(output.get());
        let cost_units = input
            .checked_mul(self.rates.input)
            .and_then(|a| output.checked_mul(self.rates.output)?.checked_add(a))
            .ok_or(Error::BudgetExceeded)?;
        let tokens = input.checked_add(output).ok_or(Error::BudgetExceeded)?;
        Ok(Reservation {
            account,
            amount: ModelBudget { tokens, cost_units },
            input,
            output,
        })
    }
}

impl Reservation {
    /// Neither dimension nor the per-run allowance changes on refusal. No lock
    /// survives this synchronous section. Once reserved there is no implicit refund.
    pub(super) fn commit(self, run: &mut Option<ModelBudget>) -> Result<EventKind> {
        let next_run = run.map(|v| v.after(self.amount)).transpose()?;
        let mut shared = self
            .account
            .0
            .remaining
            .lock()
            .map_err(|_| Error::Storage)?;
        let next_shared = shared.after(self.amount)?;
        *shared = next_shared;
        *run = next_run;
        Ok(EventKind::ModelReserved {
            input: self.input,
            output_cap: self.output,
            cost_units: self.amount.cost_units,
        })
    }
}

//! Conservative model reservations, shared by an authenticated host scope.
use crate::{Journal, Runtime};
use std::sync::{Arc, Mutex};
use toma_core::{Error, EventKind, Result, Scope};
use toma_storage::{BudgetChange, BudgetKey, BudgetStore, ModelReservation};
pub use toma_storage::{ModelBudget, TokenRates};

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

    fn debit(&self, amount: ModelBudget) -> Result<()> {
        let mut remaining = self.0.remaining.lock().map_err(|_| Error::Storage)?;
        *remaining = remaining.after(amount)?;
        Ok(())
    }
}

type Resolve = dyn Fn(&Scope) -> Option<BudgetAccount> + Send + Sync;
type ResolveStored = dyn Fn(&Scope, u64, u32) -> Option<(BudgetKey, String)> + Send + Sync;

enum Source {
    Local(Box<Resolve>),
    Stored(Arc<dyn BudgetStore>, Box<ResolveStored>),
}

pub(super) struct Meter {
    rates: TokenRates,
    source: Source,
}

impl Runtime {
    /// Meter every call via this model alias. Register a token counter first and
    /// use a provider with a declared output cap. Each request includes a user
    /// turn and must have a positive estimate. Resolve from a trusted account
    /// registry, never from a model or per-request allowance.
    pub fn model_meter(
        self,
        name: &str,
        rates: TokenRates,
        resolve: impl Fn(&Scope) -> Option<BudgetAccount> + Send + Sync + 'static,
    ) -> Result<Self> {
        self.install_meter(name, rates, Source::Local(Box::new(resolve)))
    }

    /// Use an explicitly provisioned account. Resolve the authenticated scope,
    /// process-local run ID and step into a budget key and a host-assigned,
    /// stable ID for this specific dispatch. Never use the run ID alone.
    /// A duplicate reservation is a conflict, never permission to send again.
    pub fn stored_model_meter(
        self,
        name: &str,
        rates: TokenRates,
        store: impl BudgetStore + 'static,
        resolve: impl Fn(&Scope, u64, u32) -> Option<(BudgetKey, String)> + Send + Sync + 'static,
    ) -> Result<Self> {
        self.install_meter(
            name,
            rates,
            Source::Stored(Arc::new(store), Box::new(resolve)),
        )
    }

    fn install_meter(mut self, name: &str, rates: TokenRates, source: Source) -> Result<Self> {
        let model = self
            .models
            .get_mut(name)
            .ok_or_else(|| Error::Unknown(name.into()))?;
        model.set_meter(Meter { rates, source })?;
        Ok(self)
    }
}

enum Debit {
    Local(BudgetAccount),
    Stored(Arc<dyn BudgetStore>, BudgetKey, Box<BudgetChange>),
}

pub(super) struct Reservation {
    debit: Debit,
    amount: ModelBudget,
    input: u64,
    output: u32,
}

impl Meter {
    pub(super) fn store(&self) -> Result<Arc<dyn BudgetStore>> {
        match &self.source {
            Source::Stored(store, _) => Ok(store.clone()),
            Source::Local(_) => Err(Error::Config("team budget requires a stored meter".into())),
        }
    }

    pub(super) fn stored_rates(&self) -> Result<TokenRates> {
        match &self.source {
            Source::Stored(..) => Ok(self.rates),
            Source::Local(_) => Err(Error::Config(
                "resumable loops require a stored meter".into(),
            )),
        }
    }

    pub(super) fn prepare(
        &self,
        scope: &Scope,
        model: &str,
        journal: &Journal<'_>,
        input: usize,
        output: std::num::NonZeroU32,
    ) -> Result<Reservation> {
        let input = u64::try_from(input).map_err(|_| Error::BudgetExceeded)?;
        let output = output.get();
        let amount = self.rates.quote(input, output)?;
        let debit = match &self.source {
            Source::Local(resolve) => {
                let account = resolve(scope).ok_or(Error::Denied)?;
                if &account.0.owner != scope {
                    return Err(Error::Denied);
                }
                Debit::Local(account)
            }
            Source::Stored(store, resolve) => {
                let (key, id) = resolve(scope, journal.id, journal.step).ok_or(Error::Denied)?;
                if key.scope() != scope {
                    return Err(Error::Denied);
                }
                let item = ModelReservation {
                    id,
                    model: model.into(),
                    input,
                    output_cap: output,
                    rates: self.rates,
                };
                item.amount()?;
                let change = match journal.control.and_then(|c| c.stored.as_ref()) {
                    Some(task) => task.reservation(&key, journal.step, item)?,
                    None => BudgetChange::Reserve(item),
                };
                Debit::Stored(store.clone(), key, Box::new(change))
            }
        };
        Ok(Reservation {
            debit,
            amount,
            input,
            output,
        })
    }
}

impl Reservation {
    pub(super) fn output_cap(&self) -> u32 {
        self.output
    }

    /// No dispatch before a successful, unique commit. If interrupted during
    /// storage, only a ledger lookup can establish whether the debit happened.
    pub(super) async fn commit(self, run: &mut Option<ModelBudget>) -> Result<EventKind> {
        let next_run = run.map(|v| v.after(self.amount)).transpose()?;
        match self.debit {
            Debit::Local(account) => account.debit(self.amount)?,
            Debit::Stored(store, key, change) => store.change_budget(&key, *change).await?,
        }
        *run = next_run;
        Ok(EventKind::ModelReserved {
            input: self.input,
            output_cap: u64::from(self.output),
            cost_units: self.amount.cost_units,
        })
    }
}

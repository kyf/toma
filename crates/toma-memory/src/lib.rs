//! Explicit, host-reviewed facts. No implicit learning from model or tool text.
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use toma_core::{Error, Result, Scope};
use toma_storage::InstanceKey;

pub const MAX_RECORD_BYTES: usize = 64 * 1024;

fn valid(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

/// The host supplies all fields after authenticating the caller.
#[derive(Clone, Hash, PartialEq, Eq)]
pub struct MemoryKey {
    scope: Scope,
    purpose: String,
    name: String,
}

impl MemoryKey {
    pub fn new(scope: Scope, purpose: &str, name: &str) -> Result<Self> {
        InstanceKey::validate_scope(&scope)?;
        if !valid(purpose) || !valid(name) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            scope,
            purpose: purpose.into(),
            name: name.into(),
        })
    }
    pub fn scope(&self) -> &Scope {
        &self.scope
    }
    pub fn purpose(&self) -> &str {
        &self.purpose
    }
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn encoded(&self) -> Result<String> {
        serde_json::to_string(&[
            &self.scope.tenant,
            &self.scope.subject,
            &self.scope.session,
            &self.purpose,
            &self.name,
        ])
        .map_err(|_| Error::Storage)
    }
}

/// A candidate is not permission to store or disclose the value.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MemoryFact {
    pub source: String,
    pub version: String,
    pub text: String,
    pub expires_at_ms: u64,
}

impl MemoryFact {
    fn valid(&self) -> bool {
        valid(&self.source)
            && valid(&self.version)
            && !self.text.trim().is_empty()
            && self.text.len() <= 8192
            && self.expires_at_ms != 0
    }
}

/// The host must check the current caller and purpose, including sensitivity
/// and business value for Save and the intended recipient for Disclose.
pub enum MemoryAccess<'a> {
    Read,
    Disclose(&'a MemoryFact),
    Save { expected: u64, fact: &'a MemoryFact },
    Forget { expected: u64 },
}

/// Revision zero indicates an unused key. Expired and deleted records
/// disclose no content but retain their revision for authorized cleanup.
pub struct MemorySnapshot {
    pub revision: u64,
    pub fact: Option<MemoryFact>,
}

type Authorize = dyn Fn(&MemoryKey, MemoryAccess<'_>) -> bool + Send + Sync;
type Clock = dyn Fn() -> Result<u64> + Send + Sync;

#[derive(Clone)]
pub struct MemoryBank {
    authorize: Arc<Authorize>,
    clock: Arc<Clock>,
}

impl MemoryBank {
    /// Use a fast, pure callback. Mutations check it again under the store's
    /// transaction lock, potentially on a different thread.
    pub fn new(
        authorize: impl Fn(&MemoryKey, MemoryAccess<'_>) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            authorize: Arc::new(authorize),
            clock: Arc::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|_| Error::Timeout)?
                    .as_millis()
                    .try_into()
                    .map_err(|_| Error::Timeout)
            }),
        }
    }
    /// Supply a trusted host clock in Unix milliseconds. Never use model time.
    pub fn with_clock(mut self, clock: impl Fn() -> Result<u64> + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    fn check(&self, key: &MemoryKey, access: MemoryAccess<'_>) -> Result<()> {
        if (self.authorize)(key, access) {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }

    pub async fn recall(&self, store: &dyn FactStore, key: &MemoryKey) -> Result<MemorySnapshot> {
        self.check(key, MemoryAccess::Read)?;
        let saved = store.load_fact(key).await?;
        self.check(key, MemoryAccess::Read)?;
        let Some(bytes) = saved else {
            return Ok(MemorySnapshot {
                revision: 0,
                fact: None,
            });
        };
        let Record {
            revision, mut fact, ..
        } = Record::decode(key, &bytes)?;
        if let Some(value) = &fact {
            if value.expires_at_ms <= (self.clock)()? {
                fact = None;
            } else {
                self.check(key, MemoryAccess::Disclose(value))?;
                if value.expires_at_ms <= (self.clock)()? {
                    fact = None;
                }
            }
        }
        Ok(MemorySnapshot { revision, fact })
    }

    /// Recheck time and current disclosure policy after other asynchronous
    /// reads. This alone cannot establish that a fact is still the latest revision.
    pub fn recheck_disclosure(&self, key: &MemoryKey, fact: &MemoryFact) -> Result<()> {
        self.check(key, MemoryAccess::Read)?;
        self.check(key, MemoryAccess::Disclose(fact))?;
        if fact.expires_at_ms <= (self.clock)()? {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    /// Expected zero creates a new key. A correction must name the current
    /// active revision and passes the same checks as a new candidate.
    pub async fn remember(
        &self,
        store: &dyn FactStore,
        key: &MemoryKey,
        expected: u64,
        fact: MemoryFact,
    ) -> Result<u64> {
        if !fact.valid() {
            return Err(Error::InvalidInput);
        }
        self.commit(store, key, expected, Some(fact)).await
    }

    /// Explicitly remove the current value and provenance, even after expiry.
    /// A retired key cannot be reused, including by a delayed first write.
    pub async fn forget(
        &self,
        store: &dyn FactStore,
        key: &MemoryKey,
        expected: u64,
    ) -> Result<u64> {
        self.commit(store, key, expected, None).await
    }

    async fn commit(
        &self,
        store: &dyn FactStore,
        key: &MemoryKey,
        expected: u64,
        fact: Option<MemoryFact>,
    ) -> Result<u64> {
        let change = MemoryChange {
            bank: self.clone(),
            key: key.clone(),
            expected,
            fact,
        };
        change.authorize()?;
        let next = expected.checked_add(1).ok_or(Error::Conflict)?;
        store.commit_fact(change).await?;
        Ok(next)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u8,
    key: String,
    revision: u64,
    fact: Option<MemoryFact>,
}

impl Record {
    fn decode(key: &MemoryKey, bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(Error::Storage);
        }
        let row: Self = serde_json::from_slice(bytes).map_err(|_| Error::Storage)?;
        if row.format != 1
            || row.key != key.encoded()?
            || row.revision == 0
            || row.fact.as_ref().is_some_and(|v| !v.valid())
            || (row.fact.is_none() && row.revision < 2)
            || serde_json::to_vec(&row).map_err(|_| Error::Storage)? != bytes
        {
            return Err(Error::Storage);
        }
        Ok(row)
    }
}

/// Opaque store command, authorized again after the current row is locked.
pub struct MemoryChange {
    bank: MemoryBank,
    key: MemoryKey,
    expected: u64,
    fact: Option<MemoryFact>,
}

impl MemoryChange {
    pub fn key(&self) -> &MemoryKey {
        &self.key
    }

    fn authorize(&self) -> Result<()> {
        let expected = self.expected;
        let access = match self.fact.as_ref() {
            Some(fact) => MemoryAccess::Save { expected, fact },
            None => MemoryAccess::Forget { expected },
        };
        self.bank.check(&self.key, access)
    }

    /// Call once within the same transaction as the write. Never replace a row
    /// after an error, including malformed data or a rejected policy check.
    pub fn apply(self, current: Option<&[u8]>) -> Result<Vec<u8>> {
        self.authorize()?;
        let old = current
            .map(|bytes| Record::decode(&self.key, bytes))
            .transpose()?;
        if old.as_ref().map_or(0, |r| r.revision) != self.expected {
            return Err(Error::Conflict);
        }
        if old.as_ref().is_some_and(|r| r.fact.is_none()) || (old.is_none() && self.fact.is_none())
        {
            return Err(Error::InvalidTransition);
        }
        if let Some(new) = &self.fact {
            let now = (self.bank.clock)()?;
            if new.expires_at_ms <= now
                || old
                    .as_ref()
                    .and_then(|r| r.fact.as_ref())
                    .is_some_and(|v| v.expires_at_ms <= now)
            {
                return Err(Error::Timeout);
            }
        }
        let row = Record {
            format: 1,
            key: self.key.encoded()?,
            revision: self.expected.checked_add(1).ok_or(Error::Conflict)?,
            fact: self.fact,
        };
        let bytes = serde_json::to_vec(&row).map_err(|_| Error::Storage)?;
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(Error::InvalidInput);
        }
        Ok(bytes)
    }
}

/// Trusted storage only. Host applications use MemoryBank to enforce permissions.
/// Raw snapshots must never be exposed as a read API to clients or models.
#[async_trait]
pub trait FactStore: Send + Sync {
    async fn load_fact(&self, key: &MemoryKey) -> Result<Option<Vec<u8>>>;
    async fn commit_fact(&self, change: MemoryChange) -> Result<()>;
}

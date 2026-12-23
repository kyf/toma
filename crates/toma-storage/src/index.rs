//! Optional ordered instance lookup for trusted hosts. This layer does not authorize delivery.
use crate::{InstanceKey, InstanceStore};
use async_trait::async_trait;
use toma_core::{Error, Result, Scope};

/// A request bounds inspected identities, not the number of matching events.
pub const MAX_SCAN_LIMIT: usize = 64;
// Four components of at most 256 bytes. A quote or backslash can double in JSON.
// Control characters are already rejected by InstanceKey.
pub const MAX_ENCODED_KEY_BYTES: usize = 4 * 256 * 2 + 13;

#[derive(Clone)]
pub struct InstanceRange {
    scope: Scope,
    lower: String,
    upper: String,
    limit: usize,
}

impl InstanceRange {
    /// Binary order of the canonical JSON key. Bounds are both exclusive.
    pub fn new(scope: &Scope, after: Option<&InstanceKey>, limit: usize) -> Result<Self> {
        if !(1..=MAX_SCAN_LIMIT).contains(&limit) {
            return Err(Error::InvalidInput);
        }
        if let Some(key) = after
            && key.scope() != scope
        {
            return Err(Error::Denied);
        }
        InstanceKey::validate_scope(scope)?;
        let mut prefix = serde_json::to_string(&[&scope.tenant, &scope.subject, &scope.session])
            .map_err(|_| Error::Storage)?;
        // Replace the closing bracket with the delimiter before the fourth string.
        // '-' immediately follows ',' in byte order. No LIKE or wildcard semantics.
        prefix.pop();
        let lower = match after {
            Some(key) => key.encoded()?,
            None => format!("{prefix},"),
        };
        Ok(Self {
            scope: scope.clone(),
            lower,
            upper: format!("{prefix}-"),
            limit,
        })
    }
    pub fn bounds(&self) -> (&str, &str) {
        (&self.lower, &self.upper)
    }
    /// One key of lookahead, without loading its snapshot.
    pub fn fetch_count(&self) -> usize {
        self.limit + 1
    }
    /// Verify adapter output before using a key for any lookup.
    pub fn decode(&self, encoded: Vec<String>) -> Result<Vec<InstanceKey>> {
        if encoded.len() > self.fetch_count() {
            return Err(Error::Storage);
        }
        let mut previous = self.lower.as_str();
        let mut keys = Vec::with_capacity(encoded.len());
        for raw in &encoded {
            if raw.len() > MAX_ENCODED_KEY_BYTES || raw.as_str() <= previous || raw >= &self.upper {
                return Err(Error::Storage);
            }
            let [tenant, subject, session, id]: [String; 4] =
                serde_json::from_str(raw).map_err(|_| Error::Storage)?;
            let scope = Scope {
                tenant,
                subject,
                session,
            };
            let key = InstanceKey::new(scope, &id).map_err(|_| Error::Storage)?;
            if key.scope() != &self.scope || key.encoded()? != *raw {
                return Err(Error::Storage);
            }
            keys.push(key);
            previous = raw;
        }
        Ok(keys)
    }
}

/// Return at most fetch_count canonical keys, strictly increasing within the range.
/// Implementations should seek by key and never return checkpoint contents here.
#[async_trait]
pub trait InstanceIndex: InstanceStore {
    async fn instance_keys(&self, range: &InstanceRange) -> Result<Vec<String>>;
}

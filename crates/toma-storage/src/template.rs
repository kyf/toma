//! Immutable declarative templates. The runtime owns the payload format.
//! Template names and versions are global to one trusted host registry.
use crate::{MAX_CHECKPOINT_BYTES, valid};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use toma_core::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateId {
    pub name: String,
    pub version: String,
}

impl TemplateId {
    pub fn new(name: &str, version: &str) -> Result<Self> {
        let id = Self {
            name: name.into(),
            version: version.into(),
        };
        id.validate()?;
        Ok(id)
    }
    pub fn validate(&self) -> Result<()> {
        if !valid(&self.name) || !valid(&self.version) {
            return Err(Error::Config("invalid template identity".into()));
        }
        Ok(())
    }
    pub fn encoded(&self) -> Result<String> {
        self.validate()?;
        serde_json::to_string(&[&self.name, &self.version]).map_err(|_| Error::Storage)
    }
}

/// Bounded opaque bytes. Only the runtime can interpret and authorize them.
#[derive(Clone, PartialEq, Eq)]
pub struct TemplateBytes(Vec<u8>);
impl TemplateBytes {
    pub fn new(bytes: Vec<u8>) -> Result<Self> {
        if bytes.is_empty() || bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(Error::InvalidInput);
        }
        Ok(Self(bytes))
    }
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Trusted host API. Insert once, accept identical bytes, reject all other
/// changes to the same ID. Implementations must not silently rewrite a pin.
#[async_trait]
pub trait TemplateStore: Send + Sync {
    async fn pin_template(&self, id: &TemplateId, template: TemplateBytes) -> Result<()>;
    async fn load_template(&self, id: &TemplateId) -> Result<Option<TemplateBytes>>;
}

//! The host decides whether a structured completion is acceptable in this scope.
use schemars::{JsonSchema, schema_for};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use toma_core::{Error, Result, Scope};

type Validator = dyn Fn(&Scope, Value) -> Result<Value> + Send + Sync;
pub(crate) struct Contract {
    pub schema: String,
    pub validate: Box<Validator>,
}

impl Contract {
    pub fn new<T, F>(accept: F) -> Result<Self>
    where
        T: DeserializeOwned + Serialize + JsonSchema,
        F: Fn(&Scope, &T) -> bool + Send + Sync + 'static,
    {
        let schema = serde_json::to_string(&schema_for!(T))
            .map_err(|_| Error::Config("output schema".into()))?;
        let validate = move |scope: &Scope, value: Value| {
            let item: T = match value {
                Value::String(raw) => serde_json::from_str(&raw),
                other => serde_json::from_value(other),
            }
            .map_err(|_| Error::InvalidOutput)?;
            if !accept(scope, &item) {
                return Err(Error::InvalidOutput);
            }
            serde_json::to_value(item).map_err(|_| Error::InvalidOutput)
        };
        Ok(Self {
            schema,
            validate: Box::new(validate),
        })
    }
}

pub(super) fn validate(contract: Option<&Contract>, scope: &Scope, value: Value) -> Result<Value> {
    match contract {
        Some(contract) => (contract.validate)(scope, value),
        None => Ok(value),
    }
}

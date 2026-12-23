//! Typed Rust handlers erase types only at the registry boundary.
use async_trait::async_trait;
use schemars::{JsonSchema, schema_for};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use toma_core::{Error, Result, Scope, ToolSpec};

#[async_trait]
pub trait Tool: Send + Sync {
    type Input: DeserializeOwned + JsonSchema + Send;
    type Output: Serialize + Send;
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    async fn execute(&self, scope: &Scope, input: Self::Input) -> Result<Self::Output>;
}

#[async_trait]
pub trait DynTool: Send + Sync {
    fn spec(&self) -> Result<ToolSpec>;
    async fn call(&self, scope: &Scope, args: Value) -> Result<Value>;
}

#[async_trait]
impl<T: Tool> DynTool for T {
    fn spec(&self) -> Result<ToolSpec> {
        Ok(ToolSpec {
            name: self.name().to_owned(),
            description: self.description().to_owned(),
            input_schema: serde_json::to_value(schema_for!(T::Input))
                .map_err(|_| Error::Config("input schema".into()))?,
        })
    }
    async fn call(&self, scope: &Scope, args: Value) -> Result<Value> {
        let input = serde_json::from_value(args).map_err(|_| Error::InvalidInput)?;
        let result = self.execute(scope, input).await?;
        serde_json::to_value(result).map_err(|_| Error::Tool)
    }
}

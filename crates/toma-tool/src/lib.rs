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
    /// Validate a cached definition for this scope before model use or dispatch.
    /// Must be local, cheap and side-effect free. Static definitions need no check.
    /// Implementations must still enforce authorization when executing a call.
    fn check_binding(&self, _scope: &Scope) -> Result<()> {
        Ok(())
    }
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

/// Trusted host context for a single approval-gated operation.
pub struct WriteContext<'a> {
    pub scope: &'a Scope,
    pub operation_id: &'a str,
}

/// Implement separately from a normal Tool. The external service must authorize
/// the operation, enforce idempotency and return an independently verifiable receipt.
#[async_trait]
pub trait WriteTool: Send + Sync {
    type Input: Serialize + DeserializeOwned + Send + Sync;

    fn name(&self) -> &str;
    fn version(&self) -> &str;
    /// Fast, side-effect free preflight. Check mutable business permissions again at the service.
    fn authorize(&self, scope: &Scope, input: &Self::Input) -> bool;
    async fn write(&self, context: WriteContext<'_>, input: Self::Input) -> Result<String>;
    /// Read-only reconciliation. Return None if there is no definitive receipt yet.
    async fn lookup(&self, context: WriteContext<'_>, input: Self::Input)
    -> Result<Option<String>>;
}

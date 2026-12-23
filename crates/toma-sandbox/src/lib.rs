//! An isolated capability binds the guest and backend before the run starts.
//! The runtime never substitutes a native handler for a missing backend.
use async_trait::async_trait;
use toma_core::{Result, ToolCall, ToolSpec};

#[async_trait]
pub trait Sandbox: Send + Sync {
    fn spec(&self) -> ToolSpec;
    /// Implementations must enforce their limits independently of future cancellation.
    async fn execute(&self, call: ToolCall) -> Result<serde_json::Value>;
}

mod process;
pub use process::{
    ProcessBackend, ProcessIsolation, ProcessJob, ProcessLimits, ProcessPipes, ProcessSupervisor,
};

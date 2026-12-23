//! Provider contracts isolate transport and authentication details.
use async_trait::async_trait;
use toma_core::{Reply, Result, ToolSpec, Turn};

#[derive(Default, Clone, Copy, Debug)]
pub struct ModelCapabilities {
    pub tool_calling: bool,
}

pub struct ModelRequest<'a> {
    pub instructions: &'a str,
    pub history: &'a [Turn],
    pub tools: &'a [ToolSpec],
}

#[async_trait]
pub trait ModelProvider: Send + Sync {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply>;
}

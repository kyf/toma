//! Provider contracts isolate transport and authentication details.
use async_trait::async_trait;
use toma_core::{Reply, Result, ToolSpec, Turn};

pub struct ModelRequest<'a> {
    pub instructions: &'a str,
    pub history: &'a [Turn],
    pub tools: &'a [ToolSpec],
}

#[async_trait]
pub trait ModelProvider: Send + Sync {
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply>;
}

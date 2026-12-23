//! Provider contracts isolate transport and authentication details.
use async_trait::async_trait;
use toma_core::{Error, Reply, Result, ToolCall, ToolSpec, Turn};

#[derive(Default, Clone, Copy, Debug)]
pub struct ModelCapabilities {
    pub tool_calling: bool,
}

pub struct ModelRequest<'a> {
    pub instructions: &'a str,
    pub history: &'a [Turn],
    pub tools: &'a [ToolSpec],
}

/// Adapters await each write and propagate errors. Never send tool arguments to this sink.
#[async_trait]
pub trait DeltaSink: Send {
    async fn push(&mut self, text: &str) -> Result<()>;
}

/// Return only after the provider's terminal marker. Transport EOF alone is not a completion.
#[derive(Debug, PartialEq)]
pub enum StreamEnd {
    Text,
    Tool(ToolCall),
}

#[async_trait]
pub trait ModelProvider: Send + Sync {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
    /// Opt in by implementing stream. Never convert a failed stream into a second model request.
    async fn stream(
        &self,
        _request: ModelRequest<'_>,
        _sink: &mut dyn DeltaSink,
    ) -> Result<StreamEnd> {
        Err(Error::UnsupportedModel)
    }
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply>;
}

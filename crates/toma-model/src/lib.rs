//! Provider contracts isolate transport and authentication details.
use async_trait::async_trait;
use toma_core::{Error, Reply, Result, ToolCall, ToolSpec, Turn};

#[derive(Default, Clone, Copy, Debug)]
pub struct ModelCapabilities {
    pub tool_calling: bool,
}

/// Explicit opt-in. A model can support functions without streaming them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StreamSupport {
    #[default]
    Unsupported,
    Text,
    TextAndTools,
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
    fn stream_support(&self) -> StreamSupport {
        StreamSupport::Unsupported
    }
    /// Explicit upper bound requested from the provider, if configured.
    fn max_output_tokens(&self) -> Option<std::num::NonZeroU32> {
        None
    }
    /// Declare stream_support as well. Never retry a failed stream as a second model request.
    async fn stream(
        &self,
        _request: ModelRequest<'_>,
        _sink: &mut dyn DeltaSink,
    ) -> Result<StreamEnd> {
        Err(Error::UnsupportedModel)
    }
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply>;
}

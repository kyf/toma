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

/// One provider response. A batch is a proposal, never permission to dispatch.
/// The default, non-checkpointed ToolLoop serializes 2..=32 ordinary calls.
#[derive(Debug, PartialEq)]
pub enum ModelTurn<T> {
    Single(T),
    Batch(Vec<ToolCall>),
}

impl<T> ModelTurn<T> {
    pub fn single(self) -> Result<T> {
        match self {
            Self::Single(value) => Ok(value),
            Self::Batch(_) => Err(Error::UnsupportedModel),
        }
    }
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
    /// Optional batch-aware entry points keep existing providers single-call.
    async fn generate_turn(&self, request: ModelRequest<'_>) -> Result<ModelTurn<Reply>> {
        self.generate(request).await.map(ModelTurn::Single)
    }
    async fn stream_turn(
        &self,
        request: ModelRequest<'_>,
        sink: &mut dyn DeltaSink,
    ) -> Result<ModelTurn<StreamEnd>> {
        self.stream(request, sink).await.map(ModelTurn::Single)
    }
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply>;
}

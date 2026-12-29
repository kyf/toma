//! Deterministic providers. No network, credentials or mutable global script cursor.
use async_trait::async_trait;
use toma_core::{Error, Reply, Result, Turn};
use toma_model::{DeltaSink, ModelProvider, ModelRequest, StreamEnd};

pub struct Echo;
#[async_trait]
impl ModelProvider for Echo {
    fn stream_support(&self) -> toma_model::StreamSupport {
        toma_model::StreamSupport::Text
    }
    async fn stream(
        &self,
        request: ModelRequest<'_>,
        sink: &mut dyn DeltaSink,
    ) -> Result<StreamEnd> {
        let Some(Turn::User(input)) = request.history.last() else {
            return Err(Error::Protocol);
        };
        for word in input.split_inclusive(char::is_whitespace) {
            sink.push(word).await?;
        }
        Ok(StreamEnd::Text)
    }
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply> {
        match request.history.last() {
            Some(Turn::User(s)) => Ok(Reply::Final(s.clone().into())),
            Some(Turn::ToolResult { output, .. }) => Ok(Reply::Final(output.clone())),
            _ => Err(Error::Protocol),
        }
    }
}

pub struct Scripted(pub Vec<Reply>);
#[async_trait]
impl ModelProvider for Scripted {
    fn capabilities(&self) -> toma_model::ModelCapabilities {
        toma_model::ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply> {
        let offset = request
            .history
            .iter()
            .rev()
            .take_while(|turn| !matches!(turn, Turn::User(_) | Turn::UserParts(_)))
            .filter(|turn| matches!(turn, Turn::Assistant(_)))
            .count();
        self.0.get(offset).cloned().ok_or(Error::Model)
    }
}

//! Anthropic text-only adapter. No tools, streaming or silent fallback.
use async_trait::async_trait;
use serde_json::{Value, json};
use std::num::NonZeroU32;
use toma_core::{Error, Reply, Result};
use toma_model::{ModelProvider, ModelRequest};
use toma_text_transport as wire;

pub struct Anthropic {
    endpoint: wire::Endpoint,
    model: String,
    max: NonZeroU32,
    secret: reqwest::header::HeaderValue,
}

impl Anthropic {
    pub fn new(model: &str, key: &str, max_output_tokens: u32) -> Result<Self> {
        if model.contains(':') {
            return Err(Error::Config("invalid model identifier".into()));
        }
        let max = wire::validate(model, max_output_tokens)?;
        Ok(Self {
            endpoint: wire::Endpoint::new("https://api.anthropic.com")?,
            model: model.to_owned(),
            max,
            secret: wire::credential(key, true)?,
        })
    }

    /// Override the host-owned API prefix. The adapter appends `/v1/messages`.
    pub fn with_base_url(mut self, base: impl AsRef<str>) -> Result<Self> {
        self.endpoint = wire::Endpoint::new(base.as_ref())?;
        Ok(self)
    }

    fn request(&self, request: ModelRequest<'_>) -> Result<reqwest::Request> {
        let messages = wire::messages(
            &request,
            |user, text| json!({"role":if user {"user"} else {"assistant"},"content":text}),
        )?;
        let mut body = json!({"model":self.model,"messages":messages,"max_tokens":self.max.get()});
        if !request.instructions.is_empty() {
            body["system"] = request.instructions.into();
        }
        self.endpoint
            .post(&["v1", "messages"])?
            .header("anthropic-version", "2026-10-21")
            .header("authorization", self.secret.clone())
            .json(&body)
            .build()
            .map_err(|_| Error::Model)
    }
}

fn decode(v: &Value) -> Result<Reply> {
    if v["type"] != "message" || v["role"] != "assistant" || v["stop_reason"] != "end_turn" {
        return Err(Error::Protocol);
    }
    let block = wire::single(&v["content"])?;
    if block["type"] != "text" || !block["citations"].is_null() {
        return Err(Error::Protocol);
    }
    wire::final_text(&block["text"])
}

#[async_trait]
impl ModelProvider for Anthropic {
    fn mask_credentials(&self, text: &mut toma_model::LogText<'_>) {
        if let Ok(value) = self.secret.to_str() {
            text.mask(value.strip_prefix("Bearer ").unwrap_or(value));
        }
    }
    fn max_output_tokens(&self) -> Option<NonZeroU32> {
        Some(self.max)
    }

    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply> {
        let req = self.request(request)?;
        decode(&self.endpoint.send(req).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use toma_core::Turn;

    #[test]
    fn custom_prefix_preserves_protocol_and_credentials() -> Result<()> {
        let adapter = Anthropic::new("test-model", "fixture", 42)?
            .with_base_url("https://gateway.example/team/api-v2/")?;
        let request = adapter.request(ModelRequest {
            instructions: "",
            history: &[Turn::User("hi".into())],
            tools: &[],
        })?;
        assert_eq!(
            request.url().as_str(),
            "https://gateway.example/team/api-v2/v1/messages"
        );
        assert_eq!(request.headers()["authorization"], "Bearer fixture");
        Ok(())
    }

    #[test]
    fn default_destination_history_and_output_limit() -> Result<()> {
        let adapter = Anthropic::new("test-model", "fixture", 42)?;
        assert_eq!(adapter.max_output_tokens(), NonZeroU32::new(42));
        assert!(!adapter.capabilities().tool_calling);
        let history = [
            Turn::User("first".into()),
            Turn::Assistant(Reply::Final("prior".into())),
            Turn::User("next".into()),
        ];
        let request = adapter.request(ModelRequest {
            instructions: "policy",
            history: &history,
            tools: &[],
        })?;
        let expected = "https://api.anthropic.com/v1/messages";
        assert_eq!(request.url().as_str(), expected);
        let bytes = request.body().unwrap().as_bytes().unwrap();
        let data: Value = serde_json::from_slice(bytes).unwrap();
        assert!(!data.to_string().contains("fixture"));
        assert_eq!(request.headers()["anthropic-version"], "2026-10-21");
        assert_eq!(request.headers()["authorization"], "Bearer fixture");
        assert!(request.headers()["authorization"].is_sensitive());
        assert_eq!(data["system"], "policy");
        assert_eq!(data["max_tokens"], 42);
        assert_eq!(
            data["messages"][1],
            json!({"role":"assistant","content":"prior"})
        );
        Ok(())
    }

    #[test]
    fn reject_truncation_unexpected_blocks_and_wrong_shape() {
        let sample = json!({"type":"message","role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"answer"}]});
        assert_eq!(decode(&sample), Ok(Reply::Final("answer".into())));
        let mut v = sample.clone();
        v["stop_reason"] = "max_tokens".into();
        assert_eq!(decode(&v), Err(Error::Protocol));
        let mut v = sample.clone();
        v["content"][0]["type"] = "tool_use".into();
        assert_eq!(decode(&v), Err(Error::Protocol));
        let mut v = sample;
        let blocks = v["content"].as_array_mut().unwrap();
        blocks.push(json!({"type":"thinking"}));
        assert_eq!(decode(&v), Err(Error::Protocol));
        assert_eq!(decode(&json!({})), Err(Error::Protocol));
    }
}

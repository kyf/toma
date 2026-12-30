//! Gemini text-only adapter. No tools, streaming or silent fallback.
use async_trait::async_trait;
use serde_json::{Value, json};
use std::num::NonZeroU32;
use toma_core::{Error, Reply, Result};
use toma_model::{ModelProvider, ModelRequest};
use toma_text_transport as wire;

pub struct Gemini {
    endpoint: wire::Endpoint,
    model: String,
    max: NonZeroU32,
    secret: reqwest::header::HeaderValue,
}

impl Gemini {
    pub fn new(model: &str, key: &str, max_output_tokens: u32) -> Result<Self> {
        if model.contains(':') {
            return Err(Error::Config("invalid model identifier".into()));
        }
        let max = wire::validate(model, max_output_tokens)?;
        Ok(Self {
            endpoint: wire::Endpoint::new("https://generativelanguage.googleapis.com/v1beta")?,
            model: model.to_owned(),
            max,
            secret: wire::credential(key, false)?,
        })
    }

    /// Override the host-owned API prefix. The adapter appends `/models/{model}:generateContent`.
    pub fn with_base_url(mut self, base: impl AsRef<str>) -> Result<Self> {
        self.endpoint = wire::Endpoint::new(base.as_ref())?;
        Ok(self)
    }

    fn request(&self, request: ModelRequest<'_>) -> Result<reqwest::Request> {
        let contents = wire::messages(
            &request,
            |user, text| json!({"role":if user {"user"} else {"model"},"parts":[{"text":text}]}),
        )?;
        let mut body = json!({"contents":contents,"generationConfig":{"maxOutputTokens":self.max.get(),"candidateCount":1}});
        if !request.instructions.is_empty() {
            body["systemInstruction"] = json!({"parts":[{"text":request.instructions}]});
        }
        self.endpoint
            .post(&["models", &format!("{}:generateContent", self.model)])?
            .header("x-goog-api-key", self.secret.clone())
            .json(&body)
            .build()
            .map_err(|_| Error::Model)
    }
}

fn decode(v: &Value) -> Result<Reply> {
    if !v["promptFeedback"]["blockReason"].is_null() {
        return Err(Error::Protocol);
    }
    let candidate = wire::single(&v["candidates"])?;
    let content = &candidate["content"];
    if candidate["finishReason"] != "STOP" || content["role"] != "model" {
        return Err(Error::Protocol);
    }
    let part = wire::single(&content["parts"])?;
    if part.as_object().is_none_or(|obj| obj.len() != 1) {
        return Err(Error::Protocol);
    }
    wire::final_text(&part["text"])
}

#[async_trait]
impl ModelProvider for Gemini {
    fn mask_credentials(&self, text: &mut toma_model::LogText<'_>) {
        if let Ok(value) = self.secret.to_str() {
            text.mask(value);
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
        let adapter = Gemini::new("test-model", "fixture", 42)?
            .with_base_url("https://gateway.example/team/api-v2/")?;
        let request = adapter.request(ModelRequest {
            instructions: "",
            history: &[Turn::User("hi".into())],
            tools: &[],
        })?;
        assert_eq!(
            request.url().as_str(),
            "https://gateway.example/team/api-v2/models/test-model:generateContent"
        );
        assert_eq!(request.headers()["x-goog-api-key"], "fixture");
        Ok(())
    }

    #[test]
    fn default_destination_history_and_output_limit() -> Result<()> {
        let adapter = Gemini::new("test-model", "fixture", 42)?;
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
        let expected =
            "https://generativelanguage.googleapis.com/v1beta/models/test-model:generateContent";
        assert_eq!(request.url().as_str(), expected);
        let bytes = request.body().unwrap().as_bytes().unwrap();
        let data: Value = serde_json::from_slice(bytes).unwrap();
        assert!(!data.to_string().contains("fixture"));
        assert_eq!(request.headers()["x-goog-api-key"], "fixture");
        assert!(request.headers()["x-goog-api-key"].is_sensitive());
        assert_eq!(data["systemInstruction"]["parts"][0]["text"], "policy");
        assert_eq!(data["generationConfig"]["maxOutputTokens"], 42);
        assert_eq!(
            data["contents"][1],
            json!({"role":"model","parts":[{"text":"prior"}]})
        );
        Ok(())
    }

    #[test]
    fn reject_truncation_unexpected_blocks_and_wrong_shape() {
        let sample = json!({"candidates":[{"finishReason":"STOP","content":{"role":"model","parts":[{"text":"answer"}]}}]});
        assert_eq!(decode(&sample), Ok(Reply::Final("answer".into())));
        let mut v = sample.clone();
        v["candidates"][0]["finishReason"] = "SAFETY".into();
        assert_eq!(decode(&v), Err(Error::Protocol));
        let mut v = sample.clone();
        v["candidates"][0]["content"]["parts"][0]["functionCall"] = json!({});
        assert_eq!(decode(&v), Err(Error::Protocol));
        let mut v = sample;
        let blocks = v["candidates"].as_array_mut().unwrap();
        blocks.push(json!({}));
        assert_eq!(decode(&v), Err(Error::Protocol));
        assert_eq!(decode(&json!({})), Err(Error::Protocol));
    }
}

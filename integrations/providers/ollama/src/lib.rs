//! Ollama text-only adapter. No tools, streaming or silent fallback.
use async_trait::async_trait;
use serde_json::{Value, json};
use std::num::NonZeroU32;
use toma_core::{Error, Reply, Result};
use toma_model::{ModelProvider, ModelRequest};
use toma_text_transport as wire;

pub struct Ollama {
    client: reqwest::Client,
    model: String,
    max: NonZeroU32,
}

impl Ollama {
    pub fn new(model: &str, max_output_tokens: u32) -> Result<Self> {
        let max = wire::validate(model, max_output_tokens)?;
        Ok(Self {
            client: wire::client(true)?,
            model: model.to_owned(),
            max,
        })
    }

    fn request(&self, request: ModelRequest<'_>) -> Result<reqwest::Request> {
        let mut messages = wire::messages(
            &request,
            |user, text| json!({"role":if user {"user"} else {"assistant"},"content":text}),
        )?;
        if !request.instructions.is_empty() {
            messages.insert(0, json!({"role":"system","content":request.instructions}));
        }
        let body = json!({"model":self.model,"messages":messages,"stream":false,"think":false,"options":{"num_predict":self.max.get()}});
        self.client
            .post("http://127.0.0.1:11434/api/chat")
            .json(&body)
            .build()
            .map_err(|_| Error::Model)
    }
}

fn decode(v: &Value) -> Result<Reply> {
    let message = &v["message"];
    if v["done"] != true
        || v["done_reason"] != "stop"
        || message["role"] != "assistant"
        || !message["tool_calls"].is_null()
        || !message["images"].is_null()
        || !message["thinking"].is_null()
    {
        return Err(Error::Protocol);
    }
    wire::final_text(&message["content"])
}

#[async_trait]
impl ModelProvider for Ollama {
    fn max_output_tokens(&self) -> Option<NonZeroU32> {
        Some(self.max)
    }

    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply> {
        let req = self.request(request)?;
        decode(&wire::send(&self.client, req).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use toma_core::Turn;

    #[test]
    fn fixed_destination_history_and_output_limit() -> Result<()> {
        let adapter = Ollama::new("test-model", 42)?;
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
        let expected = "http://127.0.0.1:11434/api/chat";
        assert_eq!(request.url().as_str(), expected);
        let bytes = request.body().unwrap().as_bytes().unwrap();
        let data: Value = serde_json::from_slice(bytes).unwrap();
        assert!(!data.to_string().contains("fixture"));
        assert_eq!(data["options"]["num_predict"], 42);
        assert_eq!(data["stream"], false);
        assert_eq!(
            data["messages"][0],
            json!({"role":"system","content":"policy"})
        );
        assert_eq!(
            data["messages"][2],
            json!({"role":"assistant","content":"prior"})
        );
        Ok(())
    }

    #[test]
    fn reject_truncation_unexpected_blocks_and_wrong_shape() {
        let sample = json!({"done":true,"done_reason":"stop","message":{"role":"assistant","content":"answer"}});
        assert_eq!(decode(&sample), Ok(Reply::Final("answer".into())));
        let mut v = sample.clone();
        v["done_reason"] = "length".into();
        assert_eq!(decode(&v), Err(Error::Protocol));
        let mut v = sample.clone();
        v["message"]["tool_calls"] = json!([{}]);
        assert_eq!(decode(&v), Err(Error::Protocol));
        let mut v = sample;
        v["done"] = false.into();
        assert_eq!(decode(&v), Err(Error::Protocol));
        assert_eq!(decode(&json!({})), Err(Error::Protocol));
    }
}

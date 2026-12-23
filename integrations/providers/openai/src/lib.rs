//! Minimal Chat Completions adapter. Uses a fixed HTTPS origin, no redirects or retries.
mod stream;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::time::Duration;
use toma_core::{Error, Reply, Result, ToolCall, Turn};
use toma_model::{DeltaSink, ModelProvider, ModelRequest, StreamEnd};

pub struct OpenAi {
    client: reqwest::Client,
    model: String,
    key: String,
}
impl OpenAi {
    pub fn new(model: impl Into<String>, key: impl Into<String>) -> Result<Self> {
        let (model, key) = (model.into(), key.into());
        if key.trim().is_empty() || model.trim().is_empty() {
            return Err(Error::Config("empty model or key".into()));
        }
        let client = reqwest::Client::builder()
            .https_only(true)
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| Error::Model)?;
        Ok(Self { client, model, key })
    }
}

fn encode(model: &str, req: ModelRequest<'_>) -> Result<Value> {
    let mut messages = vec![];
    if !req.instructions.is_empty() {
        messages.push(json!({"role":"developer","content":req.instructions}));
    }
    for turn in req.history {
        messages.push(match turn {
            Turn::User(text)=>json!({"role":"user","content":text}),
            Turn::Assistant(Reply::Call(c))=>json!({"role":"assistant","tool_calls":[{
                "type":"function","id":c.id,"function":{"name":c.name,"arguments":c.arguments.to_string()}
            }]}),
            Turn::ToolResult{call_id,output}=>json!({"role":"tool","tool_call_id":call_id,"content":output.to_string()}),
            Turn::Assistant(Reply::Final(v))=>json!({"role":"assistant","content":v.as_str().map(str::to_owned).unwrap_or_else(||v.to_string())}),
        });
    }
    let mut req_body = json!({"model":model,"messages":messages,"store":false});
    if !req.tools.is_empty() {
        req_body["parallel_tool_calls"] = json!(false);
        req_body["tools"]=Value::Array(req.tools.iter().map(|s|json!({
            "type":"function","function":{"name":s.name,"description":s.description,"parameters":s.input_schema}
        })).collect());
    }
    Ok(req_body)
}

fn decode(reply: Value) -> Result<Reply> {
    let choice = &reply["choices"][0];
    let message = &choice["message"];
    if message["role"] != "assistant" || !message["refusal"].is_null() {
        return Err(Error::Protocol);
    }
    match choice["finish_reason"].as_str() {
        Some("stop") if message["tool_calls"].is_null() => {
            let text = message["content"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or(Error::Protocol)?;
            Ok(Reply::Final(json!(text)))
        }
        Some("tool_calls") => {
            let [call] = message["tool_calls"]
                .as_array()
                .ok_or(Error::Protocol)?
                .as_slice()
            else {
                return Err(Error::Protocol);
            };
            if call["type"] != "function"
                || message["content"].as_str().is_some_and(|s| !s.is_empty())
            {
                return Err(Error::Protocol);
            }
            let function = &call["function"];
            let arguments: Value =
                serde_json::from_str(function["arguments"].as_str().ok_or(Error::Protocol)?)
                    .map_err(|_| Error::Protocol)?;
            if !arguments.is_object() {
                return Err(Error::Protocol);
            }
            Ok(Reply::Call(ToolCall {
                id: call["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(Error::Protocol)?
                    .into(),
                name: function["name"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(Error::Protocol)?
                    .into(),
                arguments,
            }))
        }
        _ => Err(Error::Protocol),
    }
}

impl OpenAi {
    async fn post(&self, body: &Value) -> Result<reqwest::Response> {
        let response = self
            .client
            .post("https://api.openai.com/v1/chat/completions")
            .bearer_auth(&self.key)
            .json(body)
            .send()
            .await
            .map_err(|_| Error::Model)?;
        if !response.status().is_success() {
            return Err(Error::Model);
        }
        Ok(response)
    }
}

#[async_trait]
impl ModelProvider for OpenAi {
    async fn stream(
        &self,
        request: ModelRequest<'_>,
        sink: &mut dyn DeltaSink,
    ) -> Result<StreamEnd> {
        let mut body = encode(&self.model, request)?;
        body["stream"] = json!(true);
        let mut response = self.post(&body).await?;
        let is_sse = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.split(';').next())
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("text/event-stream"));
        if !is_sse {
            return Err(Error::Protocol);
        }
        let mut decoder = stream::Decoder::default();
        while let Some(bytes) = response.chunk().await.map_err(|_| Error::Model)? {
            if let Some(end) = decoder.feed(&bytes, sink).await? {
                return Ok(end);
            }
        }
        Err(Error::Protocol)
    }
    fn capabilities(&self) -> toma_model::ModelCapabilities {
        toma_model::ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply> {
        let body = encode(&self.model, request)?;
        let mut response = self.post(&body).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Model)? {
            if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
                return Err(Error::Protocol);
            }
            bytes.extend_from_slice(&chunk);
        }
        decode(serde_json::from_slice(&bytes).map_err(|_| Error::Protocol)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip_keeps_call_id_and_roles() {
        let value = json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[{"type":"function","id":"call_2","function":{"name":"lookup","arguments":"{}"}}]}}]});
        let reply = decode(value).unwrap();
        let history = [
            Turn::User("look up".into()),
            Turn::Assistant(reply),
            Turn::ToolResult {
                call_id: "call_2".into(),
                output: json!({"ok":true}),
            },
        ];
        let encoded = encode(
            "test",
            ModelRequest {
                instructions: "rules",
                history: &history,
                tools: &[],
            },
        )
        .unwrap();
        let m = &encoded["messages"];
        assert_eq!(m[0]["role"], "developer");
        assert_eq!(m[2]["tool_calls"][0]["id"], "call_2");
        assert_eq!(m[3]["role"], "tool");
        assert_eq!(m[3]["tool_call_id"], "call_2");
    }
    #[test]
    fn incomplete_or_multiple_calls_are_rejected() {
        for finish in ["length", "content_filter", "tool_calls"] {
            let value = json!({"choices":[{"finish_reason":finish,"message":{"role":"assistant","content":"partial","tool_calls":[{},{}]}}]});
            assert_eq!(decode(value), Err(Error::Protocol));
        }
    }
    #[test]
    fn valid_text_is_returned() {
        assert_eq!(
            decode(
                json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"hello"}}]})
            ),
            Ok(Reply::Final(json!("hello")))
        );
    }
}

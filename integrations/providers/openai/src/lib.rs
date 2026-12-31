//! Chat Completions, Responses and host-owned OpenAI API operations. No redirects or retries.
pub mod api;
pub mod ark;
mod content;
mod options;
pub mod responses;
mod stream;
mod usage;
use async_trait::async_trait;
pub use responses::{Continuation, Responses};
use serde_json::{Value, json};
use std::num::NonZeroU32;
use toma_core::{Error, Reply, Result, ToolCall, Turn};
use toma_model::{DeltaSink, ModelProvider, ModelRequest, ModelState, ModelTurn, StreamEnd};
use toma_text_transport::Endpoint;

pub struct OpenAi {
    endpoint: Endpoint,
    options: options::Options,
    ark: Option<ark::Ark>,
    stream_usage: bool,
    model: String,
    key: String,
    max_completion_tokens: Option<NonZeroU32>,
}
impl OpenAi {
    pub fn new(model: impl Into<String>, key: impl Into<String>) -> Result<Self> {
        let (model, key) = (model.into(), key.into());
        if key.trim().is_empty() || model.trim().is_empty() {
            return Err(Error::Config("empty model or key".into()));
        }
        Ok(Self {
            endpoint: Endpoint::new("https://api.openai.com/v1")?,
            model,
            key,
            stream_usage: false,
            max_completion_tokens: None,
            options: options::Options::default(),
            ark: None,
        })
    }

    /// Opt in to OPENAI_MODEL, OPENAI_API_KEY and the optional OPENAI_BASE_URL.
    /// Only use a trusted process environment: the selected destination receives the key.
    pub fn from_env() -> Result<Self> {
        use std::env::{VarError, var};
        let model =
            var("OPENAI_MODEL").map_err(|_| Error::Config("invalid OPENAI_MODEL".into()))?;
        let key =
            var("OPENAI_API_KEY").map_err(|_| Error::Config("invalid OPENAI_API_KEY".into()))?;
        let provider = Self::new(model, key)?;
        match var("OPENAI_BASE_URL") {
            Ok(base) => provider.with_base_url(base),
            Err(VarError::NotPresent) => Ok(provider),
            Err(VarError::NotUnicode(_)) => Err(Error::Config("invalid OPENAI_BASE_URL".into())),
        }
    }

    /// Override the API prefix, including any version. Appends `/chat/completions`.
    pub fn with_base_url(mut self, base: impl AsRef<str>) -> Result<Self> {
        self.endpoint = Endpoint::new(base.as_ref())?;
        Ok(self)
    }

    /// Set a provider-side completion limit for ordinary and streamed requests.
    pub fn max_completion_tokens(mut self, limit: u32) -> Result<Self> {
        self.max_completion_tokens = Some(
            NonZeroU32::new(limit).ok_or_else(|| Error::Config("zero completion limit".into()))?,
        );
        Ok(self)
    }

    /// Request the usage-only SSE chunk. Off for gateways without stream_options.
    pub fn include_stream_usage(mut self) -> Self {
        self.stream_usage = true;
        self
    }
    /// Set a supported Chat tuning field. Routing, credentials, tools and limits are reserved.
    pub fn option(mut self, key: &str, value: Value) -> Result<Self> {
        self.options.add(key, value, false)?;
        Ok(self)
    }

    pub fn json_schema(self, name: &str, schema: Value) -> Result<Self> {
        self.option(
            "response_format",
            json!({"type":"json_schema","json_schema":options::schema(name,schema)?}),
        )
    }

    fn body(&self, req: ModelRequest<'_>, stream: bool) -> Result<Value> {
        let mut body = encode(&self.model, req)?;
        self.options.apply(&mut body);
        if let Some(ark) = self.ark {
            ark.chat(&mut body)?;
        }
        if let Some(limit) = self.max_completion_tokens {
            body["max_completion_tokens"] = json!(limit.get());
        }
        if stream {
            body["stream"] = json!(true);
            if self.stream_usage {
                body["stream_options"] = json!({"include_usage":true});
            }
        }
        Ok(body)
    }
}

fn function_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Some compatible endpoints restart call numbering each exchange. Keep the
/// newest ID verbatim for continuations. Rename only older pairs on the wire.
fn history_aliases(turns: &[Turn]) -> Result<std::collections::HashMap<usize, String>> {
    use std::collections::{HashMap, HashSet};
    let mut aliases = HashMap::new();
    let used: HashSet<&str> = turns
        .iter()
        .filter_map(|turn| match turn {
            Turn::Assistant(Reply::Call(c)) => Some(c.id.as_str()),
            _ => None,
        })
        .collect();
    let mut seen = HashSet::new();
    let mut current = HashSet::new();
    let mut suffix = 0usize;
    for (i, turn) in turns.iter().enumerate().rev() {
        match turn {
            Turn::User(_) | Turn::UserParts(_) => current.clear(),
            Turn::Assistant(Reply::Call(c)) => {
                if !current.insert(&c.id) {
                    return Err(Error::Protocol);
                }
                if seen.insert(&c.id) {
                    continue;
                }
                if !matches!(turns.get(i+1),Some(Turn::ToolResult{call_id,..}) if *call_id==c.id) {
                    return Err(Error::Protocol);
                }
                loop {
                    let alias = format!("toma_history_{suffix}");
                    suffix += 1;
                    if !used.contains(alias.as_str()) {
                        aliases.insert(i, alias.clone());
                        aliases.insert(i + 1, alias);
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(aliases)
}

fn encode(model: &str, req: ModelRequest<'_>) -> Result<Value> {
    if req
        .tools
        .iter()
        .any(|t| !function_name(&t.name) || t.input_schema["type"] != "object")
    {
        return Err(Error::UnsupportedModel);
    }
    let mut messages = vec![];
    if !req.instructions.is_empty() {
        messages.push(json!({"role":"developer","content":req.instructions}));
    }
    let aliases = history_aliases(req.history)?;
    for (i, turn) in req.history.iter().enumerate() {
        messages.push(match turn {
            Turn::UserParts(parts)=>json!({"role":"user","content":content::parts(parts,false)?}),
            Turn::User(text)=>json!({"role":"user","content":text}),
            Turn::Assistant(Reply::Call(c))=>json!({"role":"assistant","tool_calls":[{
                "type":"function","id":aliases.get(&i).unwrap_or(&c.id),"function":{"name":c.name,"arguments":c.arguments.to_string()}
            }]}),
            Turn::ToolResult{call_id,output}=>json!({"role":"tool","tool_call_id":aliases.get(&i).unwrap_or(call_id),"content":output.to_string()}),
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

// Chat's normalized assistant turn cannot carry vendor reasoning state back.
fn has_reasoning(v: &Value) -> bool {
    [
        "reasoning_content",
        "encrypted_content",
        "reasoning_details",
    ]
    .iter()
    .any(|key| {
        let value = &v[*key];
        !value.is_null() && value != "" && !value.as_array().is_some_and(Vec::is_empty)
    })
}

fn decode(reply: Value) -> Result<Reply> {
    if reply.get("error").is_some() {
        return Err(Error::Model);
    }
    let [choice] = reply["choices"]
        .as_array()
        .ok_or(Error::Protocol)?
        .as_slice()
    else {
        return Err(Error::Protocol);
    };
    let message = &choice["message"];
    if choice.get("index").is_some_and(|index| index != 0)
        || message["role"] != "assistant"
        || !message["refusal"].is_null()
        || !message["function_call"].is_null()
        || !message["audio"].is_null()
    {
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
            if has_reasoning(message) {
                return Err(Error::UnsupportedModel);
            }
            let [call] = message["tool_calls"]
                .as_array()
                .ok_or(Error::Protocol)?
                .as_slice()
            else {
                return Err(Error::Protocol);
            };
            if call["type"] != "function"
                || !(message["content"].is_null() || message["content"] == "")
            {
                return Err(Error::Protocol);
            }
            let function = &call["function"];
            let arguments: Value = toma_core::parse_unique_json::<true>(
                function["arguments"]
                    .as_str()
                    .ok_or(Error::Protocol)?
                    .as_bytes(),
            )
            .map_err(|_| Error::Protocol)?;
            if !arguments.is_object() {
                return Err(Error::Protocol);
            }
            Ok(Reply::Call(ToolCall {
                id: call["id"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or(Error::Protocol)?
                    .into(),
                name: function["name"]
                    .as_str()
                    .filter(|s| function_name(s))
                    .ok_or(Error::Protocol)?
                    .into(),
                arguments,
            }))
        }
        _ => Err(Error::Protocol),
    }
}

impl OpenAi {
    fn request(&self, body: &Value) -> Result<reqwest::RequestBuilder> {
        Ok(self
            .endpoint
            .post(&["chat", "completions"])?
            .bearer_auth(&self.key)
            .json(body))
    }

    async fn post(&self, body: &Value) -> Result<reqwest::Response> {
        send_inference(
            self.request(body)?,
            "chat",
            body["stream"] == true,
            self.ark.is_some(),
        )
        .await
    }
}

// Only fixed route labels and status codes. Never format a request, URL,
// header, response body or transport error, even when payload tracing is on.
async fn send_inference(
    request: reqwest::RequestBuilder,
    route: &'static str,
    stream: bool,
    ark: bool,
) -> Result<reqwest::Response> {
    log::debug!(target: "toma::openai", "event=request route={route} stream={stream} ark={ark}");
    let response = request.send().await.map_err(|err| {
        log::error!(
            target: "toma::openai",
            "event=transport_error route={route} timeout={} connect={}",
            err.is_timeout(), err.is_connect(),
        );
        Error::Model
    })?;
    let status = response.status();
    if !status.is_success() {
        log::error!(target: "toma::openai", "event=http_failure route={route} status={}", status.as_u16());
        return Err(Error::Model);
    }
    log::debug!(target: "toma::openai", "event=response_headers route={route} status={}", status.as_u16());
    Ok(response)
}

#[async_trait]
impl ModelProvider for OpenAi {
    fn mask_credentials(&self, text: &mut toma_model::LogText<'_>) {
        text.mask(&self.key);
    }
    fn accepts_parts(&self) -> bool {
        true
    }
    fn stream_support(&self) -> toma_model::StreamSupport {
        toma_model::StreamSupport::TextAndTools
    }
    fn max_output_tokens(&self) -> Option<NonZeroU32> {
        self.max_completion_tokens
    }
    async fn stream(
        &self,
        request: ModelRequest<'_>,
        sink: &mut dyn DeltaSink,
    ) -> Result<StreamEnd> {
        self.stream_in(request, sink, &mut ModelState::default())
            .await?
            .single()
    }
    async fn stream_in(
        &self,
        request: ModelRequest<'_>,
        sink: &mut dyn DeltaSink,
        state: &mut ModelState,
    ) -> Result<ModelTurn<StreamEnd>> {
        state.take_usage();
        let body = self.body(request, true)?;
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
                if let Some(u) = decoder.usage() {
                    state.report_usage(u)?;
                }
                return Ok(ModelTurn::Single(end));
            }
        }
        Err(Error::Protocol)
    }
    fn capabilities(&self) -> toma_model::ModelCapabilities {
        toma_model::ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply> {
        self.generate_in(request, &mut ModelState::default())
            .await?
            .single()
    }
    async fn generate_in(
        &self,
        request: ModelRequest<'_>,
        state: &mut ModelState,
    ) -> Result<ModelTurn<Reply>> {
        state.take_usage();
        let body = self.body(request, false)?;
        let mut response = self.post(&body).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Model)? {
            if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
                return Err(Error::Protocol);
            }
            bytes.extend_from_slice(&chunk);
        }
        let doc = toma_core::parse_unique_json::<true>(&bytes).map_err(|_| Error::Protocol)?;
        let usage = usage::parse(&doc["usage"], true)?;
        let reply = decode(doc)?;
        if let Some(u) = usage {
            state.report_usage(u)?;
        }
        Ok(ModelTurn::Single(reply))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_api_and_per_instance_destinations() -> Result<()> {
        let first = OpenAi::new("model", "fixture")?;
        let custom =
            OpenAi::new("model", "other")?.with_base_url("https://gateway.example/route")?;
        let default = first.request(&json!({}))?.build().unwrap();
        let changed = custom.request(&json!({}))?.build().unwrap();
        assert_eq!(
            default.url().as_str(),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            changed.url().as_str(),
            "https://gateway.example/route/chat/completions"
        );
        assert_eq!(default.headers()["authorization"], "Bearer fixture");
        assert_eq!(changed.headers()["authorization"], "Bearer other");
        Ok(())
    }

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

    #[test]
    fn output_limit_is_opt_in_and_shared_by_both_modes() {
        let req = || ModelRequest {
            instructions: "x",
            history: &[],
            tools: &[],
        };
        let provider = OpenAi::new("fixture", "unused").unwrap();
        assert!(
            provider
                .body(req(), false)
                .unwrap()
                .get("max_completion_tokens")
                .is_none()
        );
        let provider = provider.max_completion_tokens(128).unwrap();
        assert_eq!(provider.max_output_tokens().unwrap().get(), 128);
        for stream in [false, true] {
            let body = provider.body(req(), stream).unwrap();
            assert_eq!(body["max_completion_tokens"], 128);
            assert_eq!(body.get("stream").is_some(), stream);
        }
        assert!(provider.max_completion_tokens(0).is_err());
    }
    #[test]
    fn only_supported_function_shapes_can_be_sent() {
        for (name, kind) in [
            ("space name", "object"),
            ("lookup", "integer"),
            ("客户", "object"),
        ] {
            let tool = toma_core::ToolSpec {
                name: name.into(),
                description: "".into(),
                input_schema: json!({"type":kind}),
            };
            assert_eq!(
                encode(
                    "fixture",
                    ModelRequest {
                        instructions: "",
                        history: &[],
                        tools: &[tool]
                    }
                ),
                Err(Error::UnsupportedModel)
            );
        }
    }
    #[test]
    fn rejects_extra_choices_mixed_or_legacy_results() {
        let ok =
            json!({"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"ok"}});
        assert_eq!(decode(json!({"choices":[ok,ok]})), Err(Error::Protocol));
        assert_eq!(
            decode(json!({"choices":[ok],"error":{}})),
            Err(Error::Model)
        );
        for key in ["audio", "function_call"] {
            let mut legacy = ok.clone();
            legacy["message"][key] = json!({});
            assert_eq!(decode(json!({"choices":[legacy]})), Err(Error::Protocol));
        }
        let mut wrong = ok;
        wrong["index"] = json!(1);
        assert_eq!(decode(json!({"choices":[wrong]})), Err(Error::Protocol));
        for (name, id, content) in [
            ("lookup", " ", Value::Null),
            ("invalid name", "c", Value::Null),
            ("lookup", "c", json!([])),
        ] {
            let choice = json!({"index":0,"finish_reason":"tool_calls","message":{"role":"assistant",
                "content":content,"tool_calls":[{"type":"function","id":id,"function":{"name":name,"arguments":"{}"}}]}});
            assert_eq!(decode(json!({"choices":[choice]})), Err(Error::Protocol));
        }
    }
}

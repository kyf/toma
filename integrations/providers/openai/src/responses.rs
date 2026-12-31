//! Responses API with explicit per-session continuation and tool dispatch.
use super::{OpenAi, function_name};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::{collections::HashSet, num::NonZeroU32};
use toma_core::{Error, Reply, Result, ToolCall, Turn, parse_unique_json};
use toma_model::{
    DeltaSink, ModelCapabilities, ModelProvider, ModelRequest, ModelTurn, StreamEnd, StreamSupport,
};

mod events;
mod state;
pub use state::Continuation;
use toma_model::ModelState;
#[cfg(test)]
mod tests;
const LIMIT: usize = 4 * 1024 * 1024;

pub struct Responses {
    pub(crate) transport: OpenAi,
    batch: bool,
    strict: bool,
    mode: Continuation,
    owner: std::sync::Arc<()>,
}

impl Responses {
    pub(crate) fn reset_binding(&mut self) {
        self.owner = std::sync::Arc::new(());
    }
    pub fn new(model: impl Into<String>, key: impl Into<String>, max_output: u32) -> Result<Self> {
        Self::from_transport(OpenAi::new(model, key)?, max_output)
    }

    /// Use the same explicit environment configuration as [OpenAi::from_env].
    pub fn from_env(max_output: u32) -> Result<Self> {
        Self::from_transport(OpenAi::from_env()?, max_output)
    }

    fn from_transport(transport: OpenAi, max_output: u32) -> Result<Self> {
        Ok(Self {
            transport: transport.max_completion_tokens(max_output)?,
            batch: false,
            strict: false,
            mode: Continuation::Stateless,
            owner: std::sync::Arc::new(()),
        })
    }

    /// Override the API prefix, including any version. Appends `/responses`.
    pub fn with_base_url(mut self, base: impl AsRef<str>) -> Result<Self> {
        self.transport = self.transport.with_base_url(base)?;
        self.reset_binding();
        Ok(self)
    }

    /// Opt in only for a non-checkpointed default ToolLoop.
    pub fn allow_batches(mut self) -> Self {
        self.batch = true;
        self
    }

    /// Stateful modes use a Runtime session or the explicit ModelState methods.
    pub fn continuation(mut self, mode: Continuation) -> Self {
        self.mode = mode;
        self.reset_binding();
        self
    }
    pub fn strict_functions(mut self) -> Self {
        self.strict = true;
        self
    }
    pub fn option(mut self, key: &str, value: Value) -> Result<Self> {
        self.transport.options.add(key, value, true)?;
        Ok(self)
    }
    pub fn json_schema(self, name: &str, schema: Value) -> Result<Self> {
        let mut value = super::options::schema(name, schema)?;
        value["type"] = "json_schema".into();
        self.option("text", json!({"format":value}))
    }
    fn request(&self, body: &Value) -> Result<reqwest::RequestBuilder> {
        Ok(self
            .transport
            .endpoint
            .post(&["responses"])?
            .bearer_auth(&self.transport.key)
            .json(body))
    }
    async fn send(&self, body: &Value, stream: bool) -> Result<reqwest::Response> {
        let response = super::send_inference(
            self.request(body)?,
            "responses",
            stream,
            self.transport.ark.is_some(),
        )
        .await?;
        let expected = if stream {
            "text/event-stream"
        } else {
            "application/json"
        };
        if !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .is_some_and(|s| s.trim().eq_ignore_ascii_case(expected))
        {
            return Err(Error::Protocol);
        }
        Ok(response)
    }
}

/// Pure codec for offline fixtures. The returned object contains private conversation data.
pub fn encode(
    model: &str,
    cap: NonZeroU32,
    req: ModelRequest<'_>,
    stream: bool,
    batch: bool,
) -> Result<Value> {
    encode_for(model, cap, req, stream, batch, false)
}

fn encode_for(
    model: &str,
    cap: NonZeroU32,
    req: ModelRequest<'_>,
    stream: bool,
    batch: bool,
    ark: bool,
) -> Result<Value> {
    let mut input = Vec::new();
    let mut outstanding = None;
    let aliases = super::history_aliases(req.history)?;
    for (i, turn) in req.history.iter().enumerate() {
        if outstanding.is_some() && !matches!(turn, Turn::ToolResult { .. }) {
            return Err(Error::Protocol);
        }
        input.push(match turn {
            Turn::UserParts(parts)=>json!({"role":"user","content":super::content::response_parts(parts,ark)?}),
            Turn::User(s)=>json!({"role":"user","content":s}),
            Turn::Assistant(Reply::Final(value))=> json!({"role":"assistant","content":value.as_str().map(str::to_owned).unwrap_or_else(||value.to_string())}),
            Turn::Assistant(Reply::Call(c))=>{
                if !function_name(&c.name) || c.id.trim().is_empty() || !c.arguments.is_object() {
                    return Err(Error::Protocol);
                }
                outstanding=Some(&c.id);
                json!({"type":"function_call","name":c.name,"arguments":c.arguments.to_string(),"call_id":aliases.get(&i).unwrap_or(&c.id)})
            }
            Turn::ToolResult{call_id,output}=>{
                if outstanding.take()!=Some(call_id) {return Err(Error::Protocol);}
                json!({"type":"function_call_output","call_id":aliases.get(&i).unwrap_or(call_id),"output":output.to_string()})
            }
        });
    }
    if outstanding.is_some() || input.is_empty() {
        return Err(Error::Protocol);
    }
    let mut body = json!({"model":model,"input":input,"store":false,"stream":stream,"max_output_tokens":cap.get()});
    if !req.instructions.is_empty() {
        body["instructions"] = json!(req.instructions);
    }
    if !req.tools.is_empty() {
        let mut tools = vec![];
        let mut names = HashSet::new();
        for spec in req.tools {
            if !function_name(&spec.name)
                || !names.insert(&spec.name)
                || spec.input_schema["type"] != "object"
            {
                return Err(Error::UnsupportedModel);
            }
            tools.push(json!({"type":"function","name":spec.name,"description":spec.description,"parameters":spec.input_schema,"strict":false}));
        }
        body["tools"] = Value::Array(tools);
        body["parallel_tool_calls"] = json!(batch);
    }
    Ok(body)
}

fn required(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Error::Protocol)
}

fn parse(bytes: &[u8]) -> Result<Value> {
    if bytes.len() > LIMIT {
        return Err(Error::StreamLimit);
    }
    parse_unique_json::<true>(bytes).map_err(|_| Error::Protocol)
}

/// Decode a complete Responses JSON document. The Runtime still owns dispatch.
pub fn decode(bytes: &[u8], batch: bool) -> Result<ModelTurn<Reply>> {
    output(&parse(bytes)?, batch)
}

fn output(response: &Value, batch: bool) -> Result<ModelTurn<Reply>> {
    checked_output(response, batch, false)
}

fn checked_output(response: &Value, batch: bool, continuing: bool) -> Result<ModelTurn<Reply>> {
    if response["status"] != "completed"
        || !response["error"].is_null()
        || !response["incomplete_details"].is_null()
    {
        return Err(Error::Protocol);
    }
    let items = response["output"].as_array().ok_or(Error::Protocol)?;
    let mut ids = HashSet::new();
    let mut calls = vec![];
    let mut text = None;
    let mut reasoning = false;
    for item in items {
        if !item["status"].is_null() && item["status"] != "completed" {
            return Err(Error::Protocol);
        }
        match item["type"].as_str() {
            Some("message")
                if item["role"] == "assistant" && item["phase"] == "commentary" && continuing =>
            {
                if !item["content"].as_array().is_some_and(|p| {
                    !p.is_empty()
                        && p.iter()
                            .all(|v| v["type"] == "output_text" && v["text"].is_string())
                }) {
                    return Err(Error::Protocol);
                }
            }
            Some("message")
                if item["role"] == "assistant"
                    && text.is_none()
                    && (item["phase"].is_null() || item["phase"] == "final_answer") =>
            {
                let [part] = item["content"]
                    .as_array()
                    .ok_or(Error::Protocol)?
                    .as_slice()
                else {
                    return Err(Error::Protocol);
                };
                if part["type"] != "output_text" {
                    return Err(Error::Protocol);
                }
                text = Some(required(&part["text"])?);
            }
            Some("function_call") => {
                let id = required(&item["call_id"])?;
                let name = required(&item["name"])?;
                let arguments = parse(required(&item["arguments"])?.as_bytes())?;
                if calls.len() >= 32
                    || !function_name(name)
                    || !ids.insert(id)
                    || !arguments.is_object()
                {
                    return Err(Error::Protocol);
                }
                calls.push(ToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments,
                });
            }
            Some("reasoning") => reasoning = true,
            _ => return Err(Error::Protocol),
        }
    }
    // Stateless history cannot preserve reasoning items required for a follow-up.
    if reasoning && !calls.is_empty() && !continuing {
        return Err(Error::UnsupportedModel);
    }
    match (text, calls.len()) {
        (Some(s), 0) => Ok(ModelTurn::Single(Reply::Final(json!(s)))),
        (None, 1) => Ok(ModelTurn::Single(Reply::Call(calls.remove(0)))),
        (None, 2..) if batch => Ok(ModelTurn::Batch(calls)),
        _ => Err(Error::Protocol),
    }
}

#[async_trait]
impl ModelProvider for Responses {
    fn mask_credentials(&self, text: &mut toma_model::LogText<'_>) {
        self.transport.mask_credentials(text);
    }
    fn uses_continuation(&self) -> bool {
        self.mode != Continuation::Stateless
    }
    fn continuation_binds_instructions(&self) -> bool {
        self.transport.ark.is_some_and(|ark| ark.cached())
    }
    fn accepts_parts(&self) -> bool {
        true
    }
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    fn stream_support(&self) -> StreamSupport {
        StreamSupport::TextAndTools
    }
    fn max_output_tokens(&self) -> Option<NonZeroU32> {
        self.transport.max_completion_tokens
    }
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        self.generate_turn(req).await?.single()
    }
    async fn generate_turn(&self, req: ModelRequest<'_>) -> Result<ModelTurn<Reply>> {
        if self.uses_continuation() {
            return Err(Error::UnsupportedModel);
        }
        self.generate_in(req, &mut ModelState::default()).await
    }
    async fn generate_in(
        &self,
        req: ModelRequest<'_>,
        state: &mut ModelState,
    ) -> Result<ModelTurn<Reply>> {
        state.take_usage();
        let body = self.body(&req, false, state)?;
        let mut resp = self.send(&body, false).await?;
        let mut bytes = vec![];
        while let Some(chunk) = resp.chunk().await.map_err(|_| Error::Model)? {
            if chunk.len() > LIMIT - bytes.len() {
                return Err(Error::StreamLimit);
            }
            bytes.extend_from_slice(&chunk);
        }
        let doc = parse(&bytes)?;
        let result = checked_output(&doc, self.batch, self.uses_continuation())?;
        let usage = super::usage::parse(&doc["usage"], false)?;
        self.advance(state, &req, body, &doc, &result)?;
        if let Some(u) = usage {
            state.report_usage(u)?;
        }
        Ok(result)
    }
    async fn stream(&self, req: ModelRequest<'_>, sink: &mut dyn DeltaSink) -> Result<StreamEnd> {
        self.stream_turn(req, sink).await?.single()
    }
    async fn stream_turn(
        &self,
        req: ModelRequest<'_>,
        sink: &mut dyn DeltaSink,
    ) -> Result<ModelTurn<StreamEnd>> {
        if self.uses_continuation() {
            return Err(Error::UnsupportedModel);
        }
        self.stream_in(req, sink, &mut ModelState::default()).await
    }
    async fn stream_in(
        &self,
        req: ModelRequest<'_>,
        sink: &mut dyn DeltaSink,
        state: &mut ModelState,
    ) -> Result<ModelTurn<StreamEnd>> {
        state.take_usage();
        let body = self.body(&req, true, state)?;
        let mut resp = self.send(&body, true).await?;
        let mut events = events::Decoder::new(self.uses_continuation());
        while let Some(chunk) = resp.chunk().await.map_err(|_| Error::Model)? {
            if let Some(end) = events.feed(&chunk, self.batch, sink).await? {
                if self.uses_continuation() {
                    let doc = events.terminal().ok_or(Error::Protocol)?;
                    let turn = checked_output(doc, self.batch, true)?;
                    self.advance(state, &req, body, doc, &turn)?;
                }
                if let Some(u) = events.usage() {
                    state.report_usage(u)?;
                }
                return Ok(end);
            }
        }
        Err(Error::Protocol)
    }
}

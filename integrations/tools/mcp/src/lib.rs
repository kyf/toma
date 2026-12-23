//! MCP 2026-07-28 tools subset. A host fixes the remote endpoint and approves the
//! discovered tool names before registration. Only complete JSON results are accepted.
mod stdio;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
pub use stdio::Stdio;
use toma_core::{Error, Result, Scope, ToolSpec};
use toma_tool::DynTool;

pub const VERSION: &str = "2026-07-28";
const LIMIT: usize = 1_048_576;

#[async_trait]
pub trait Transport: Send + Sync {
    async fn exchange(&self, request: Value) -> Result<Value>;
}

/// Host-configured HTTPS endpoint. Redirects disabled. Never take this URL from a model.
pub struct Http {
    client: reqwest::Client,
    url: reqwest::Url,
}
impl Http {
    pub fn new(endpoint: &str) -> Result<Self> {
        let url = reqwest::Url::parse(endpoint).map_err(|_| Error::Config("MCP URL".into()))?;
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::Denied);
        }
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| Error::Tool)?;
        Ok(Self { client, url })
    }
}
#[async_trait]
impl Transport for Http {
    async fn exchange(&self, request: Value) -> Result<Value> {
        let method = request["method"].as_str().ok_or(Error::Protocol)?;
        let mut builder = self
            .client
            .post(self.url.clone())
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", VERSION)
            .header("Mcp-Method", method)
            .json(&request);
        if method == "tools/call" {
            builder = builder.header(
                "Mcp-Name",
                request["params"]["name"].as_str().ok_or(Error::Protocol)?,
            );
        }
        let mut reply = builder.send().await.map_err(|_| Error::Tool)?;
        let mime = reply
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next());
        if !reply.status().is_success() || mime != Some("application/json") {
            return Err(Error::Protocol);
        }
        let mut buf = Vec::new();
        while let Some(chunk) = reply.chunk().await.map_err(|_| Error::Tool)? {
            if buf.len() + chunk.len() > LIMIT {
                return Err(Error::Protocol);
            }
            buf.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&buf).map_err(|_| Error::Protocol)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteSpec {
    name: String,
    #[serde(default)]
    description: String,
    input_schema: Value,
    #[serde(default, deserialize_with = "present_schema")]
    output_schema: Option<Value>,
}

fn present_schema<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

// Compile once at discovery. Never resolve references through the filesystem or network.
fn compile_schema(value: &Value) -> Result<jsonschema::Validator> {
    if value["type"] != "object"
        || value
            .get("$schema")
            .is_some_and(|v| v != "https://json-schema.org/draft/2020-12/schema")
    {
        return Err(Error::Protocol);
    }
    jsonschema::draft202012::options()
        .offline()
        .with_pattern_options(
            jsonschema::PatternOptions::regex()
                .size_limit(1_048_576)
                .dfa_size_limit(1_048_576),
        )
        .build(value)
        .map_err(|_| Error::Protocol)
}

pub struct Client {
    transport: Box<dyn Transport>,
    namespace: String,
    next: AtomicU64,
}
fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
impl Client {
    pub fn new(namespace: &str, transport: impl Transport + 'static) -> Result<Arc<Self>> {
        if !valid_name(namespace) {
            return Err(Error::Config("MCP namespace".into()));
        }
        Ok(Arc::new(Self {
            transport: Box::new(transport),
            namespace: namespace.into(),
            next: AtomicU64::new(1),
        }))
    }
    async fn rpc(&self, method: &str, mut params: Value) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":VERSION,
            "io.modelcontextprotocol/clientInfo":{"name":"toma","version":env!("CARGO_PKG_VERSION")},
            "io.modelcontextprotocol/clientCapabilities":{}});
        let mut response = self
            .transport
            .exchange(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        if response["jsonrpc"] != "2.0"
            || response["id"].as_u64() != Some(id)
            || response.get("error").is_some()
            || response["result"]["resultType"] != "complete"
        {
            return Err(Error::Protocol);
        }
        Ok(response["result"].take())
    }
    pub async fn discover(self: &Arc<Self>) -> Result<Vec<RemoteTool>> {
        let mut params = json!({});
        let mut tools = vec![];
        let mut names = HashSet::new();
        let mut cursors = HashSet::new();
        for _ in 0..32 {
            let mut result = self.rpc("tools/list", params).await?;
            let page: Vec<RemoteSpec> =
                serde_json::from_value(result["tools"].take()).map_err(|_| Error::Protocol)?;
            for remote in page {
                let name = format!("{}__{}", self.namespace, remote.name);
                if !valid_name(&remote.name)
                    || name.len() > 64
                    || !names.insert(name.clone())
                    || tools.len() >= 1024
                {
                    return Err(Error::Protocol);
                }
                tools.push(RemoteTool {
                    client: Arc::clone(self),
                    remote: remote.name,
                    input: compile_schema(&remote.input_schema)?,
                    output: remote
                        .output_schema
                        .as_ref()
                        .map(compile_schema)
                        .transpose()?,
                    spec: ToolSpec {
                        name,
                        description: remote.description,
                        input_schema: remote.input_schema,
                    },
                });
            }
            let Some(cursor) = result.get("nextCursor") else {
                return Ok(tools);
            };
            let cursor = cursor.as_str().ok_or(Error::Protocol)?;
            if cursor.is_empty() || !cursors.insert(cursor.to_owned()) {
                return Err(Error::Protocol);
            }
            params = json!({"cursor":cursor});
        }
        Err(Error::Protocol)
    }
}

pub struct RemoteTool {
    client: Arc<Client>,
    remote: String,
    input: jsonschema::Validator,
    output: Option<jsonschema::Validator>,
    spec: ToolSpec,
}
#[async_trait]
impl DynTool for RemoteTool {
    fn spec(&self) -> Result<ToolSpec> {
        Ok(self.spec.clone())
    }
    async fn call(&self, _scope: &Scope, args: Value) -> Result<Value> {
        if !args.is_object() || !self.input.is_valid(&args) {
            return Err(Error::InvalidInput);
        }
        let mut result = self
            .client
            .rpc("tools/call", json!({"name":self.remote,"arguments":args}))
            .await?;
        if let Some(flag) = result.get("isError")
            && flag.as_bool().ok_or(Error::Protocol)?
        {
            return Err(Error::Tool);
        }
        if !result["content"].is_array() {
            return Err(Error::Protocol);
        }
        if let Some(schema) = &self.output
            && !schema.is_valid(&result["structuredContent"])
        {
            return Err(Error::Protocol);
        }
        // The remote transport metadata is not part of the model-facing result.
        result
            .as_object_mut()
            .ok_or(Error::Protocol)?
            .remove("_meta");
        Ok(result)
    }
}

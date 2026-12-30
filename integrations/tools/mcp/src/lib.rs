//! MCP 2026-07-28 tools subset. A host fixes the remote endpoint and approves the
//! discovered tool names before registration. Only complete JSON results are accepted.
mod catalog;
pub use catalog::{CatalogChange, CatalogEntry, CatalogReview, CatalogSnapshot};
mod endpoint;
pub use endpoint::HttpEndpoint;
mod server;
pub use server::Server;
mod isolated;
mod stdio;
mod wire;
pub use isolated::IsolatedTool;
mod streamable;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
pub use stdio::Stdio;
pub use streamable::Http;
use tokio::sync::{Semaphore, watch};
use toma_core::{Error, Result, Scope, ToolSpec};
use toma_tool::DynTool;

pub const VERSION: &str = "2026-07-28";
const LIMIT: usize = 1_048_576;

#[async_trait]
pub trait Transport: Send + Sync {
    async fn exchange(&self, request: Value) -> Result<Value>;
}

// Progress and logs can be discarded without exposing their payloads to a model.
// This subset does not support server requests or subscription notifications.
fn discard_notification(message: &Value) -> Result<()> {
    if message["jsonrpc"] != "2.0"
        || message.get("id").is_some()
        || message.get("result").is_some()
        || message.get("error").is_some()
        || !message["params"].is_object()
        || !matches!(
            message["method"].as_str(),
            Some("notifications/progress" | "notifications/message")
        )
    {
        return Err(Error::Protocol);
    }
    Ok(())
}

// A server request or notification must never double as a response.
fn validate_response(response: &Value, id: u64) -> Result<()> {
    if response["jsonrpc"] != "2.0"
        || response["id"].as_u64() != Some(id)
        || response.get("method").is_some()
        || response.get("params").is_some()
        || response.get("error").is_some() == response.get("result").is_some()
    {
        return Err(Error::Protocol);
    }
    Ok(())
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
    bound_scope: Option<Scope>,
    namespace: String,
    next: AtomicU64,
    scan: Semaphore,
    catalog: watch::Sender<()>,
}
fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
impl Client {
    /// Unbound transport. Use [Self::scoped] for an identity-specific catalog.
    pub fn new(namespace: &str, transport: impl Transport + 'static) -> Result<Arc<Self>> {
        Self::build(namespace, transport, None)
    }
    /// Bind an externally authenticated transport to one trusted host scope.
    /// This local check sends no identity fields and does not authenticate the peer.
    pub fn scoped(
        namespace: &str,
        transport: impl Transport + 'static,
        scope: Scope,
    ) -> Result<Arc<Self>> {
        if !server::valid_scope(&scope) {
            return Err(Error::InvalidInput);
        }
        Self::build(namespace, transport, Some(scope))
    }

    fn build(
        namespace: &str,
        transport: impl Transport + 'static,
        bound_scope: Option<Scope>,
    ) -> Result<Arc<Self>> {
        if !valid_name(namespace) {
            return Err(Error::Config("MCP namespace".into()));
        }
        Ok(Arc::new(Self {
            transport: Box::new(transport),
            bound_scope,
            namespace: namespace.into(),
            next: AtomicU64::new(1),
            scan: Semaphore::new(1),
            catalog: watch::Sender::new(()),
        }))
    }
    async fn rpc(&self, method: &str, mut params: Value) -> Result<Value> {
        let operation = match method {
            "tools/list" => "list",
            "tools/call" => "call",
            _ => "other",
        };
        log::debug!(target: "toma::mcp", "event=rpc_started operation={operation}");
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":VERSION,
            "io.modelcontextprotocol/clientInfo":{"name":"toma","version":env!("CARGO_PKG_VERSION")},
            "io.modelcontextprotocol/clientCapabilities":{}});
        let mut response = self
            .transport
            .exchange(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await
            .inspect_err(
                |_| log::error!(target: "toma::mcp", "event=exchange_failed operation={operation}"),
            )?;
        validate_response(&response, id).inspect_err(
            |_| log::error!(target: "toma::mcp", "event=invalid_envelope operation={operation}"),
        )?;
        if response.get("error").is_some() || response["result"]["resultType"] != "complete" {
            return Err(Error::Protocol);
        }
        log::debug!(target: "toma::mcp", "event=rpc_finished operation={operation}");
        Ok(response["result"].take())
    }
    /// Initial discovery and subsequent scans have the same revocation semantics.
    /// See [Self::refresh] before reusing a client across registrations.
    pub async fn discover(self: &Arc<Self>) -> Result<Vec<RemoteTool>> {
        self.refresh().await
    }

    /// Revoke this client's previous handles, then return a complete new list.
    ///
    /// The first poll invalidates even unchanged tools. A concurrent scan gets
    /// Error::Conflict. Failure or cancellation never restores the old handles.
    /// The host must vet the new definitions before registering them.
    pub async fn refresh(self: &Arc<Self>) -> Result<Vec<RemoteTool>> {
        Ok(self.scan().await?.1)
    }

    async fn scan(self: &Arc<Self>) -> Result<(watch::Receiver<()>, Vec<RemoteTool>)> {
        let _scan = self.scan.try_acquire().map_err(|_| Error::Conflict)?;
        self.catalog.send_replace(());
        let revision = self.catalog.subscribe();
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
                    revision: revision.clone(),
                    remote: remote.name,
                    input: compile_schema(&remote.input_schema)?,
                    output: remote
                        .output_schema
                        .as_ref()
                        .map(compile_schema)
                        .transpose()?,
                    output_schema: remote.output_schema,
                    spec: ToolSpec {
                        name,
                        description: remote.description,
                        input_schema: remote.input_schema,
                    },
                });
            }
            let Some(cursor) = result.get("nextCursor") else {
                log::debug!(
                    target: "toma::mcp",
                    "event=catalog_ready pages={} tools={}",
                    cursors.len() + 1, tools.len(),
                );
                return Ok((revision, tools));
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
    // Never advance this receiver. A handle belongs to exactly one scan.
    revision: watch::Receiver<()>,
    remote: String,
    input: jsonschema::Validator,
    output: Option<jsonschema::Validator>,
    output_schema: Option<Value>,
    spec: ToolSpec,
}
#[async_trait]
impl DynTool for RemoteTool {
    fn spec(&self) -> Result<ToolSpec> {
        self.ensure_current()?;
        Ok(self.spec.clone())
    }
    fn check_binding(&self, scope: &Scope) -> Result<()> {
        if self.client.bound_scope.as_ref().is_some_and(|s| s != scope) {
            return Err(Error::Denied);
        }
        self.ensure_current()
    }
    async fn call(&self, scope: &Scope, args: Value) -> Result<Value> {
        self.check_binding(scope)?;
        self.invoke(args).await
    }
}

fn check_revision(revision: &watch::Receiver<()>) -> Result<()> {
    if matches!(revision.has_changed(), Ok(false)) {
        Ok(())
    } else {
        Err(Error::Denied)
    }
}

impl RemoteTool {
    fn ensure_current(&self) -> Result<()> {
        check_revision(&self.revision)
    }

    async fn invoke(&self, args: Value) -> Result<Value> {
        self.ensure_current()?;
        let mut revoked = self.revision.clone();
        let result = tokio::select! {
            biased;
            _ = revoked.changed() => return Err(Error::Denied),
            result = self.invoke_current(args) => result,
        };
        // A transport can complete in the same poll as revocation.
        self.ensure_current()?;
        result
    }

    async fn invoke_current(&self, args: Value) -> Result<Value> {
        if !args.is_object() || !self.input.is_valid(&args) {
            return Err(Error::InvalidInput);
        }
        self.ensure_current()?;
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

#[cfg(test)]
mod response_tests;

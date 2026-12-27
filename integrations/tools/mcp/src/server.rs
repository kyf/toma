//! In-process endpoint for the same tools subset as Client. No network
//! listeners, implicit exports, authentication from JSON, or automatic retries.
use super::{Client, LIMIT, Transport, VERSION, valid_name};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use toma_core::{Action, Error, Result, Scope};
use toma_runtime::{Agent, Runtime};

const MAX_EXPORTS: usize = 64;
const MAX_INPUT: usize = 64 * 1024;
pub(crate) const PROTOCOL: &str = "io.modelcontextprotocol/protocolVersion";

type Allow = dyn Fn(&Scope, &str) -> bool + Send + Sync;
struct Export {
    description: String,
    runtime: Runtime,
    agent: Agent,
}

/// A closed catalog of host-selected agents. Each export owns its runtime
/// and the original tool, budget, sandbox and output checks.
pub struct Server {
    allow: Arc<Allow>,
    entries: BTreeMap<String, Export>,
}

pub(crate) fn valid_scope(scope: &Scope) -> bool {
    [&scope.tenant, &scope.subject, &scope.session]
        .iter()
        .all(|s| !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    jsonrpc: String,
    id: u64,
    method: String,
    params: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    name: String,
    arguments: Arguments,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    input: String,
}

// Count encoded bytes without allocating a second unbounded JSON buffer.
fn fits(value: &Value) -> bool {
    struct Budget(usize);
    impl std::io::Write for Budget {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(buf.len())
                .ok_or(std::io::ErrorKind::InvalidData)?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Budget(LIMIT), value).is_ok()
}

fn fail(id: u64, code: i32) -> Value {
    let message = match code {
        -32601 => "Method not found",
        _ => "Invalid params",
    };
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn failed_call(id: u64) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":{"resultType":"complete","isError":true,
        "content":[{"type":"text","text":"Agent unavailable"}]}})
}

fn specification(name: &str, description: &str) -> Value {
    json!({
        "name":name, "description":description,
        "inputSchema":{"type":"object","required":["input"],"additionalProperties":false,
            "properties":{"input":{"type":"string","minLength":1,"maxLength":MAX_INPUT}}},
        "outputSchema":{"type":"object","required":["output"],"additionalProperties":false,
            "properties":{"output":{}}}
    })
}

impl Server {
    /// The host supplies a live authorization check for each public alias.
    /// It runs during discovery, invocation, runtime actions and delivery.
    pub fn new(allow: impl Fn(&Scope, &str) -> bool + Send + Sync + 'static) -> Self {
        Self {
            allow: Arc::new(allow),
            entries: BTreeMap::new(),
        }
    }

    /// Only explicitly reviewed exports. Never expose an approval-gated
    /// write as an ordinary tool. Descriptions must be safe for discovery.
    pub fn export(
        mut self,
        name: &str,
        description: &str,
        runtime: Runtime,
        agent: Agent,
    ) -> Result<Self> {
        if !valid_name(name)
            || name.len() > 61
            || description.trim().is_empty()
            || description.len() > 1024
            || description.chars().any(char::is_control)
        {
            return Err(Error::InvalidInput);
        }
        if !agent.definition().write_tools.is_empty() {
            return Err(Error::Denied);
        }
        if self.entries.contains_key(name) {
            return Err(Error::Conflict);
        }
        if self.entries.len() >= MAX_EXPORTS {
            return Err(Error::Full);
        }
        let allow = self.allow.clone();
        let alias = name.to_owned();
        let runtime = runtime.policy(move |scope: &Scope, _: &Action| allow(scope, &alias));
        self.entries.insert(
            name.into(),
            Export {
                description: description.into(),
                runtime,
                agent,
            },
        );
        Ok(self)
    }

    /// Bind an authenticated host identity without putting it in the wire
    /// request. Do not share a discovered tool catalog across identities.
    pub fn client(self: &Arc<Self>, namespace: &str, scope: Scope) -> Result<Arc<Client>> {
        if !valid_scope(&scope)
            || self
                .entries
                .keys()
                .any(|n| namespace.len() + 2 + n.len() > 64)
        {
            return Err(Error::InvalidInput);
        }
        Client::build(
            namespace,
            Local {
                server: self.clone(),
                scope: scope.clone(),
            },
            Some(scope),
        )
    }

    /// Handle one decoded request. The transport host is responsible for raw
    /// frame bounds and authentication. This subset accepts only u64 IDs.
    pub async fn handle(&self, scope: &Scope, request: Value) -> Result<Value> {
        self.handle_authorized(scope, request, || true).await
    }

    pub(crate) async fn handle_authorized(
        &self,
        scope: &Scope,
        request: Value,
        authorized: impl Fn() -> bool + Send + Sync,
    ) -> Result<Value> {
        if !valid_scope(scope) || !authorized() {
            return Err(Error::Denied);
        }
        if !request.is_object() || !fits(&request) {
            return Err(Error::Protocol);
        }
        let Request {
            jsonrpc,
            id,
            method,
            mut params,
        } = serde_json::from_value(request).map_err(|_| Error::Protocol)?;
        if jsonrpc != "2.0" || !params.is_object() {
            return Err(Error::Protocol);
        }
        let Some(meta) = params.as_object_mut().and_then(|obj| obj.remove("_meta")) else {
            return Ok(fail(id, -32602));
        };
        if meta[PROTOCOL] != VERSION {
            return Ok(fail(id, -32602));
        }
        match method.as_str() {
            "tools/list" if params == json!({}) => {
                let tools: Vec<_> = self
                    .entries
                    .iter()
                    .filter(|(name, _)| (self.allow)(scope, name))
                    .map(|(name, export)| specification(name, &export.description))
                    .collect();
                Ok(
                    json!({"jsonrpc":"2.0","id":id,"result":{"resultType":"complete","tools":tools}}),
                )
            }
            "tools/list" => Ok(fail(id, -32602)),
            "tools/call" => {
                if !params["arguments"].is_object() {
                    return Ok(fail(id, -32602));
                }
                let Ok(Call { name, arguments }) = serde_json::from_value(params) else {
                    return Ok(fail(id, -32602));
                };
                if arguments.input.trim().is_empty() || arguments.input.len() > MAX_INPUT {
                    return Ok(fail(id, -32602));
                }
                // Unknown and unauthorized aliases are indistinguishable.
                let Some(export) = self
                    .entries
                    .get(&name)
                    .filter(|_| (self.allow)(scope, &name))
                else {
                    return Ok(fail(id, -32602));
                };
                let report = export
                    .runtime
                    .run_authorized(&export.agent, scope, &arguments.input, authorized)
                    .await;
                let Ok(output) = report.output else {
                    return Ok(failed_call(id));
                };
                if !fits(&output) || !(self.allow)(scope, &name) {
                    return Ok(failed_call(id));
                }
                let text = match &output {
                    Value::String(s) => s.clone(),
                    value => serde_json::to_string(value).map_err(|_| Error::Protocol)?,
                };
                let response = json!({"jsonrpc":"2.0","id":id,"result":{
                    "resultType":"complete","isError":false,
                    "content":[{"type":"text","text":text}],
                    "structuredContent":{"output":output}
                }});
                if !fits(&response) {
                    return Ok(failed_call(id));
                }
                Ok(response)
            }
            _ => Ok(fail(id, -32601)),
        }
    }
}

struct Local {
    server: Arc<Server>,
    scope: Scope,
}

#[async_trait]
impl Transport for Local {
    async fn exchange(&self, request: Value) -> Result<Value> {
        self.server.handle(&self.scope, request).await
    }
}

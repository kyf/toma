//! Bind one locally pinned MCP tool to fresh supervised stdio processes.
use crate::{Client, Stdio, compile_schema, valid_name};
use async_trait::async_trait;
use serde_json::Value;
use toma_core::{Error, Result, ToolCall, ToolSpec};
use toma_sandbox::{ProcessSupervisor, Sandbox};

pub struct IsolatedTool {
    supervisor: ProcessSupervisor,
    namespace: String,
    spec: ToolSpec,
    input: jsonschema::Validator,
    output_schema: Option<Value>,
}

impl IsolatedTool {
    /// The host supplies an unqualified tool name, its trusted description and exact schemas.
    /// The model sees only the host description under the qualified name.
    pub fn new(
        supervisor: ProcessSupervisor,
        namespace: &str,
        mut spec: ToolSpec,
        output_schema: Option<Value>,
    ) -> Result<Self> {
        if !valid_name(namespace)
            || !valid_name(&spec.name)
            || namespace.len() + spec.name.len() + 2 > 64
        {
            return Err(Error::Config("invalid isolated MCP name".into()));
        }
        let input = compile_schema(&spec.input_schema)?;
        if let Some(schema) = &output_schema {
            compile_schema(schema)?;
        }
        spec.name = format!("{namespace}__{}", spec.name);
        Ok(Self {
            supervisor,
            namespace: namespace.into(),
            spec,
            input,
            output_schema,
        })
    }
}

#[async_trait]
impl Sandbox for IsolatedTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    async fn execute(&self, call: ToolCall) -> Result<Value> {
        if call.name != self.spec.name || call.id.trim().is_empty() {
            return Err(Error::Denied);
        }
        if !call.arguments.is_object() || !self.input.is_valid(&call.arguments) {
            return Err(Error::InvalidInput);
        }
        let namespace = self.namespace.clone();
        let spec = self.spec.clone();
        let output_schema = self.output_schema.clone();
        let deadline = self.supervisor.limits().wall_time;
        self.supervisor
            .run(move |pipes| async move {
                let client =
                    Client::new(&namespace, Stdio::new(pipes.stdin, pipes.stdout, deadline)?)?;
                let tool = client
                    .discover()
                    .await?
                    .into_iter()
                    .find(|t| t.spec.name == spec.name)
                    .ok_or(Error::Denied)?;
                if tool.spec.input_schema != spec.input_schema
                    || tool.output_schema != output_schema
                {
                    return Err(Error::Denied);
                }
                tool.invoke(call.arguments).await
            })
            .await
    }
}

//! A narrow WASM adapter for computation. The host supplies a bounded module at registration.
//! Guest ABI: export run(i32) -> i32. No imports, WASI, environment or filesystem.
use async_trait::async_trait;
use serde_json::{Value, json};
use toma_core::{Error, Result, ToolCall, ToolSpec};
use toma_sandbox::Sandbox;
use wasmtime::{Config, Engine, Instance, Module, Store, StoreLimitsBuilder};

pub struct WasmTool {
    name: String,
    module: Module,
    fuel: u64,
    memory_bytes: usize,
}
impl WasmTool {
    pub fn new(name: &str, bytes: &[u8], fuel: u64, memory_bytes: usize) -> Result<Self> {
        if bytes.len() > 262_144
            || name.trim().is_empty()
            || !(1..=10_000_000).contains(&fuel)
            || !(1..=64 * 1024 * 1024).contains(&memory_bytes)
        {
            return Err(Error::Sandbox);
        }
        let mut config = Config::new();
        config
            .consume_fuel(true)
            .wasm_multi_memory(false)
            .wasm_memory64(false);
        let engine = Engine::new(&config).map_err(|_| Error::Sandbox)?;
        let module = Module::new(&engine, bytes).map_err(|_| Error::Sandbox)?;
        if module.imports().next().is_some() {
            return Err(Error::Sandbox);
        }
        Ok(Self {
            name: name.into(),
            module,
            fuel,
            memory_bytes,
        })
    }
}
#[async_trait]
impl Sandbox for WasmTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.clone(),
            description: "Run isolated i32 computation".into(),
            input_schema: json!({"type":"object","properties":{"value":{"type":"integer","minimum":i32::MIN,"maximum":i32::MAX}},"required":["value"],"additionalProperties":false}),
        }
    }
    async fn execute(&self, call: ToolCall) -> Result<Value> {
        if call.name != self.name {
            return Err(Error::Denied);
        }
        let args = call
            .arguments
            .as_object()
            .filter(|o| o.len() == 1)
            .ok_or(Error::InvalidInput)?;
        let value = args
            .get("value")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .ok_or(Error::InvalidInput)?;
        let module = self.module.clone();
        let (fuel, bytes) = (self.fuel, self.memory_bytes);
        tokio::task::spawn_blocking(move || {
            let limits = StoreLimitsBuilder::new()
                .memory_size(bytes)
                .instances(1)
                .memories(1)
                .tables(0)
                .trap_on_grow_failure(true)
                .build();
            let mut store = Store::new(module.engine(), limits);
            store.limiter(|limits| limits);
            store.set_fuel(fuel).map_err(|_| Error::Sandbox)?;
            let instance = Instance::new(&mut store, &module, &[]).map_err(|_| Error::Sandbox)?;
            let run = instance
                .get_typed_func::<i32, i32>(&mut store, "run")
                .map_err(|_| Error::Sandbox)?;
            run.call(&mut store, value)
                .map(Value::from)
                .map_err(|_| Error::Sandbox)
        })
        .await
        .map_err(|_| Error::Sandbox)?
    }
}

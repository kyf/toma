//! Two host-mounted handlers. All credentials and IDs are offline fixtures.
use bytes::Bytes;
use http::{Request, header};
use http_body_util::Full;
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use toma::{
    Agent, AgentTemplate, Error, InstanceLimits, InstancePool, Reply, Result, Runtime, Scope,
    TemplateId, Tool, ToolCall, async_trait,
};
use toma_mock::{Echo, Scripted};
use toma_server::{HttpTrace, Server, TraceSeed, propagate_trace};

fn registry(rt: &Runtime, agent: Agent) -> Result<InstancePool<'_>> {
    InstancePool::new(
        rt,
        InstanceLimits {
            max_live_per_tenant: 1,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 4,
            lifetime: Duration::from_secs(5),
        },
    )?
    .register(AgentTemplate::new(agent, "v1", |s, parent| {
        s.tenant == "demo" && parent.is_none()
    })?)
}

fn request(bearer: &str) -> Request<Full<Bytes>> {
    Request::post("https://desk.invalid/v1/runs")
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from_static(
            br#"{"agent":"desk","input":"ticket-7"}"#,
        )))
        .unwrap()
}

struct Lookup(Arc<Mutex<Option<HttpTrace>>>);
#[async_trait]
impl Tool for Lookup {
    type Input = BTreeMap<String, String>;
    type Output = bool;
    fn name(&self) -> &str {
        "lookup"
    }
    fn description(&self) -> &str {
        "Look up one demonstration ticket"
    }
    async fn execute(&self, scope: &Scope, _: Self::Input) -> Result<bool> {
        let rt = Runtime::new(Echo);
        let pool = registry(&rt, Agent::builder("lookup").build()?)?;
        // The host knows this is an authenticated service-to-service hop.
        let downstream = Server::new(
            &pool,
            1,
            |token| match token {
                "service-fixture" => Scope::new("demo", "reader", "lookup").ok(),
                _ => None,
            },
            |s, alias, _| s.subject == "reader" && alias == "desk",
        )?
        .export("desk", TemplateId::new("lookup", "v1")?)?
        .with_tracing(|_, _| Some(TraceSeed::new(3, 4, true).ok()?.accept_trusted_parent()));

        let mut req = request("service-fixture");
        let attached = propagate_trace(scope, &mut req, |owner, uri| {
            owner.subject == "operator" && uri == "https://desk.invalid/v1/runs"
        })?;
        if !attached {
            return Err(Error::Unavailable);
        }
        let reply = downstream.handle(req).await;
        *self.0.lock().unwrap() = reply.extensions().get::<HttpTrace>().copied();
        Ok(reply.status().is_success())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let observed = Arc::new(Mutex::new(None));
    let rt = Runtime::new(Scripted(vec![
        Reply::Call(ToolCall {
            id: "one".into(),
            name: "lookup".into(),
            arguments: json!({}),
        }),
        Reply::Final(json!("done")),
    ]))
    .tool(Lookup(observed.clone()))?;
    let pool = registry(&rt, Agent::builder("support").tool("lookup").build()?)?;
    // The public ingress always starts a new root. Use fresh host IDs in production.
    let entry = Server::new(
        &pool,
        1,
        |token| match token {
            "user-fixture" => Scope::new("demo", "operator", "dialog").ok(),
            _ => None,
        },
        |s, alias, _| s.subject == "operator" && alias == "desk",
    )?
    .export("desk", TemplateId::new("support", "v1")?)?
    .with_tracing(|_, _| TraceSeed::new(1, 2, true).ok());
    let reply = entry.handle(request("user-fixture")).await;
    let root = reply
        .extensions()
        .get::<HttpTrace>()
        .ok_or(Error::Protocol)?;
    let child = observed.lock().unwrap().ok_or(Error::Protocol)?;
    assert_eq!(root.trace_id, child.trace_id);
    assert_eq!(Some(root.span_id), child.parent_span_id);
    assert_ne!(root.run_id, child.run_id);
    assert!(!reply.headers().contains_key("traceparent"));
    println!("linked=true distinct_runs=true public_trace_header=false");
    Ok(())
}

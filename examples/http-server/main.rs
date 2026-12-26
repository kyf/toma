use bytes::Bytes;
use http::Request;
use http_body_util::{BodyExt, Full};
use std::time::Duration;
use toma::{Agent, AgentTemplate, InstanceLimits, InstancePool, Runtime, Scope, TemplateId};
use toma_mock::Echo;
use toma_server::Server;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = Runtime::new(Echo);
    let template =
        AgentTemplate::new(Agent::builder("support").build()?, "v1", |scope, parent| {
            scope.tenant == "demo" && scope.subject == "operator" && parent.is_none()
        })?;
    let pool = InstancePool::new(
        &runtime,
        InstanceLimits {
            max_live_per_tenant: 2,
            max_depth: 0,
            max_pairs: 1,
            tree_steps: 2,
            lifetime: Duration::from_secs(10),
        },
    )?
    .register(template)?;
    // Offline fixture only. A real host resolves credentials in its own identity service.
    let server = Server::new(
        &pool,
        4,
        |credential| match credential {
            "offline-fixture" => Scope::new("demo", "operator", "job-7").ok(),
            _ => None,
        },
        |scope, alias, template| {
            scope.subject == "operator" && alias == "help" && template.version == "v1"
        },
    )?
    .export("help", TemplateId::new("support", "v1")?)?;
    let request = Request::post("/v1/runs")
        .header("content-type", "application/json")
        .header("authorization", "Bearer offline-fixture")
        .body(Full::new(Bytes::from_static(
            br#"{"agent":"help","input":"ticket-7"}"#,
        )))?;
    let reply = server.handle(request).await;
    assert_eq!(reply.status(), 200);
    let data = reply.into_body().collect().await?.to_bytes();
    println!("{}", std::str::from_utf8(&data)?);
    Ok(())
}

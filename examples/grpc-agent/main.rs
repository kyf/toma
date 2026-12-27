//! In-process unary call. A network host supplies HTTP/2 and authenticates the caller.
use bytes::{BufMut, Bytes, BytesMut};
use http::{Request, Version, header};
use http_body_util::{BodyExt, Full};
use prost::Message;
use std::time::Duration;
use toma::{Agent, AgentTemplate, InstanceLimits, InstancePool, Runtime, Scope, TemplateId};
use toma_grpc::{RUN_PATH, RunRequest, RunResponse, run};
use toma_mock::Echo;
use toma_server::Server;

fn call(alias: &str) -> Request<Full<Bytes>> {
    let request = RunRequest {
        agent: alias.into(),
        input: "ticket-7".into(),
    };
    let mut wire = BytesMut::new();
    wire.put_u8(0);
    wire.put_u32(request.encoded_len() as u32);
    request.encode(&mut wire).unwrap();
    Request::post(RUN_PATH)
        .version(Version::HTTP_2)
        .header(header::TE, "trailers")
        .header(header::CONTENT_TYPE, "application/grpc+proto")
        .header(header::AUTHORIZATION, "Bearer demo")
        .header("grpc-timeout", "5S")
        .body(Full::new(wire.freeze()))
        .unwrap()
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = Runtime::new(Echo);
    let agent = Agent::from_toml(include_str!("../hello-agent/agent.toml"))?;
    let pool = InstancePool::new(
        &runtime,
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
    })?)?;
    let server = Server::new(
        &pool,
        2,
        |token| match token {
            "demo" => Scope::new("demo", "reader", "demo-run").ok(),
            _ => None,
        },
        |scope, alias, pin| scope.subject == "reader" && alias == "desk" && pin.version == "v1",
    )?
    .export("desk", TemplateId::new("hello", "v1")?)?;
    for (alias, expected) in [("desk", "0"), ("hello", "7")] {
        let reply = run(call(alias), |req| server.handle(req)).await;
        let body = reply.into_body().collect().await?;
        assert_eq!(body.trailers().unwrap()["grpc-status"], expected);
        let wire = body.to_bytes();
        if expected == "0" {
            assert_eq!(wire[0], 0);
            assert_eq!(
                u32::from_be_bytes(wire[1..5].try_into()?) as usize,
                wire.len() - 5
            );
            let value = RunResponse::decode(&wire[5..])?;
            assert_eq!(
                serde_json::from_slice::<String>(&value.output_json)?,
                "ticket-7"
            );
            assert_eq!(value.steps, 2);
        } else {
            assert!(wire.is_empty());
        }
    }
    println!("grpc output=ticket-7 steps=2 denied=7");
    Ok(())
}

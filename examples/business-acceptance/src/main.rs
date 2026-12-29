//! Host-owned assertions. No external requests unless explicitly run with --live.
#[cfg(target_os = "linux")]
mod coding;
mod education;
mod sales;

use serde_json::{Value, json};
use std::num::NonZeroU32;
use toma::{
    Error, ModelCapabilities, ModelProvider, ModelRequest, ModelTurn, Reply, Runtime, async_trait,
};
use toma_openai::{Responses, responses};

type Check<T = ()> = Result<T, Box<dyn std::error::Error>>;

enum Fixture {
    Sales,
    Text(Value),
}

fn runtime(live: bool, fixture: Fixture) -> Check<Runtime> {
    if live {
        let provider = Responses::new(
            std::env::var("OPENAI_MODEL")?,
            std::env::var("OPENAI_API_KEY")?,
            1024,
        )?;
        return Ok(Runtime::new(if matches!(fixture, Fixture::Sales) {
            provider.allow_batches()
        } else {
            provider
        }));
    }
    Ok(Runtime::new(fixture))
}

#[async_trait]
impl ModelProvider for Fixture {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, req: ModelRequest<'_>) -> toma::Result<Reply> {
        self.generate_turn(req).await?.single()
    }
    async fn generate_turn(&self, req: ModelRequest<'_>) -> toma::Result<ModelTurn<Reply>> {
        let body = responses::encode("offline", NonZeroU32::new(1024).unwrap(), req, false, true)?;
        let input = body["input"].as_array().ok_or(Error::Protocol)?;
        let message = |value: Value| json!([{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":value.to_string()}]}]);
        let output = match self {
            Self::Sales if input.len() == 1 => {
                assert_eq!(body["tools"].as_array().unwrap().len(), 2);
                let call = |name: &str, id: &str| json!({"type":"function_call","call_id":id,"name":name,"arguments":"{\"customer_id\":7}"});
                json!([call("customer", "a"), call("consent", "b")])
            }
            Self::Sales => {
                assert_eq!(input.len(), 5);
                assert_eq!(input[2]["call_id"], "a");
                assert_eq!(input[4]["call_id"], "b");
                let get = |i: usize| -> toma::Result<Value> {
                    serde_json::from_str(input[i]["output"].as_str().ok_or(Error::Protocol)?)
                        .map_err(|_| Error::Protocol)
                };
                if get(2)?["days_inactive"] != 16 || get(4)?["permitted"] != true {
                    return Err(Error::Denied);
                }
                message(json!({"customer_id":7}))
            }
            Self::Text(v) => message(v.clone()),
        };
        let wire = json!({"id":"synthetic","status":"completed","output":output});
        responses::decode(wire.to_string().as_bytes(), true)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Check {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let (all, live) = match args.as_slice() {
        [] => (false, false),
        [s] if s == "--all" => (true, false),
        [s] if s == "--live" => (true, true),
        _ => return Err("expected no arguments, --all, or --live".into()),
    };
    if all && (!cfg!(target_os = "linux") || std::env::var("TOMA_TEST_IMAGE").is_err()) {
        return Err("use bash scripts/check-container.sh to prepare the guest".into());
    }
    let sales = sales::check(live).await?;
    println!("{sales}");
    let education = education::check(live).await?;
    println!("{education}");
    if all {
        #[cfg(target_os = "linux")]
        {
            let coding = coding::check(live).await?;
            println!("{coding}");
            println!(
                "{}",
                json!({"suite":"business-v1","passed":3,"model":if live {"live"}else{"fixture"},"crm":"temporary-sqlite","sandbox":"docker"})
            );
        }
    } else {
        println!("business-v1 partial=2/3 coding=requires-docker");
    }
    Ok(())
}

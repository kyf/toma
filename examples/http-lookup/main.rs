use reqwest::{Request, Response, ResponseBuilderExt};
use serde::Deserialize;
use serde_json::json;
use toma::{
    Agent, Error, Result, Runtime, Scope, Workflow, WorkflowInput, WorkflowStep, async_trait,
};
use toma_http::{HttpLookup, Transport};
use toma_mock::Echo;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Order {
    id: String,
    account: String,
    state: String,
}

struct Demo;
#[async_trait]
impl Transport for Demo {
    async fn get(&self, _: &Scope, request: Request) -> Result<Response> {
        assert_eq!(
            request.url().as_str(),
            "https://orders.invalid/lookup?id=A7"
        );
        Ok(http::Response::builder()
            .url(request.url().clone())
            .header("content-type", "application/json")
            .body(r#"{"id":"A7","account":"sales","state":"shipped"}"#)
            .map_err(|_| Error::Tool)?
            .into())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let lookup = HttpLookup::with_transport(
        "order",
        "Read one order status",
        "https://orders.invalid/lookup",
        |s, id| s.tenant == "demo" && s.subject == "sales" && id == "A7",
        |s, id, order: Order| {
            (s.subject == order.account && id == order.id).then(|| json!({"state":order.state}))
        },
        Demo,
    )?;
    let flow = Workflow::new(vec![WorkflowStep::Tool {
        name: "order".into(),
        input: WorkflowInput::Fixed(json!({"id":"A7"})),
    }])?;
    let agent = Agent::builder("orders")
        .tool("order")
        .strategy(flow)
        .build()?;
    let rt = Runtime::new(Echo).tool(lookup)?;
    for subject in ["sales", "guest"] {
        let scope = Scope::new("demo", subject, "lookup")?;
        match rt.run(&agent, &scope, "Status of A7").await.output {
            Ok(result) => println!("{subject} {result}"),
            Err(Error::Denied) => println!("{subject} denied"),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

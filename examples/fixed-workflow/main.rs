use serde_json::{Value, json};
use toma::{
    Agent, Error, Result, Runtime, Scope, Workflow,
    WorkflowInput::{Fixed, Previous},
    WorkflowStep::{Branch, Model, Tool},
};
use toma_mock::Echo;

#[toma::tool(description = "Look up the review requirement for a demo order")]
async fn inspect(scope: &Scope, order: String) -> Result<Value> {
    if scope.tenant != "demo" || scope.subject != "sales" {
        return Err(Error::Denied);
    }
    match order.as_str() {
        "order-7" => Ok(json!({"review": true})),
        "order-8" => Ok(json!({"review": false})),
        _ => Err(Error::InvalidInput),
    }
}

#[toma::tool(description = "Format a routing suggestion without submitting an order")]
async fn suggest(_scope: &Scope, queue: String) -> Result<String> {
    Ok(format!("route={queue}"))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    toma::init_logging_from_env()?;
    let route = |queue: &str| Tool {
        name: "suggest".into(),
        input: Fixed(json!(queue)),
    };
    let workflow = Workflow::new(vec![
        Model,
        Tool {
            name: "inspect".into(),
            input: Previous,
        },
        Branch {
            field: "review".into(),
            if_true: vec![route("review")],
            if_false: vec![route("standard")],
        },
    ])?;
    let agent = Agent::builder("order-routing")
        .tool("inspect")
        .tool("suggest")
        .strategy(workflow)
        .max_steps(4)
        .build()?;
    let runtime = Runtime::new(Echo).tool(inspect())?.tool(suggest())?;
    let scope = Scope::new("demo", "sales", "orders")?;
    for order in ["order-7", "order-8"] {
        let report = runtime.run(&agent, &scope, order).await;
        println!("{order} {} steps {}", report.steps, report.output?);
    }
    Ok(())
}

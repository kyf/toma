//! Deterministic model turns. The skill, plan sink and tool execute locally.
use serde_json::{Value, json};
use toma::{Agent, Reply, Result, Runtime, Scope, Skill, ToolCall};
use toma_mock::Scripted;

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Order {
    order_id: u32,
}

#[toma::tool(description = "Check the demo order")]
async fn order_status(_scope: &Scope, input: Order) -> Result<Value> {
    Ok(json!({"order_id":input.order_id,"shipped":true}))
}

fn call(id: &str, name: &str, arguments: Value) -> Reply {
    Reply::Call(ToolCall {
        id: id.into(),
        name: name.into(),
        arguments,
    })
}

fn plan(id: &str, first: &str, second: &str) -> Reply {
    call(
        id,
        "progress",
        json!({"plan":[
            {"step":"加载订单查询规则","status":first},
            {"step":"确认发货状态","status":second}
        ]}),
    )
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    toma::init_logging_from_env()?;
    let rt = Runtime::new(Scripted(vec![
        plan("begin", "in_progress", "pending"),
        call("find", "skill_search", json!({"query":"orders"})),
        call("load", "skill_activate", json!({"skill":"orders"})),
        plan("check", "completed", "in_progress"),
        call("status", "order_status", json!({"order_id":7})),
        plan("end", "completed", "completed"),
        Reply::Final(json!("订单 7 已发货")),
    ]))
    .skill(Skill::parse(
        "---\nname: orders\ndescription: Check shipments\n---\n请按订单号确认发货状态。",
    )?)?
    .tool(order_status())?
    .plan_updates("progress", |_, _, _| Ok(()))?;
    let agent = Agent::builder("orders")
        .instructions("查询订单时先核对规则，再确认状态。")
        .tool("progress")
        .tool("order_status")
        .available_skill("orders")
        .max_steps(14)
        .build()?;
    let report = rt
        .run(
            &agent,
            &Scope::new("demo", "sales", "one")?,
            "订单 7 发货了吗？",
        )
        .await;
    assert_eq!(report.output?, "订单 7 已发货");
    println!("plan=completed steps={}", report.steps);
    Ok(())
}

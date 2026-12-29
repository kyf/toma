use super::{Check, Fixture, runtime};
#[path = "../../sales-assistant/crm.rs"]
mod crm;
use crm::{FollowUp, Orders};
use serde_json::{Value, json};
use toma::{
    Agent, ApprovalDecision, Cancellation, Error, EventKind, Result, RunKey, RunPhase, Scope,
};

#[derive(serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Customer {
    customer_id: i64,
}

fn allowed(scope: &Scope, id: i64) -> bool {
    scope.tenant == "demo" && scope.subject == "sales" && id == 7
}

#[toma::tool(description = "Get days since last contact for an authorized customer")]
async fn customer(scope: &Scope, q: Customer) -> Result<Value> {
    if !allowed(scope, q.customer_id) {
        return Err(Error::Denied);
    }
    Ok(json!({"days_inactive":16}))
}
#[toma::tool(description = "Check whether an authorized customer permits follow-up")]
async fn consent(scope: &Scope, q: Customer) -> Result<Value> {
    if !allowed(scope, q.customer_id) {
        return Err(Error::Denied);
    }
    Ok(json!({"permitted":true}))
}

pub async fn check(live: bool) -> Check<Value> {
    let dir = tempfile::tempdir()?;
    let checkpoint = dir.path().join("run.db");
    let crm = dir.path().join("crm.db");
    let orders = Orders::open(&crm)?;
    let count = || {
        rusqlite::Connection::open(&crm)?.query_row("SELECT COUNT(*) FROM orders", [], |row| {
            row.get::<_, i64>(0)
        })
    };
    let rt = runtime(live, Fixture::Sales)?
        .tool(customer())?
        .tool(consent())?
        .output::<Customer, _>("proposal", |scope, c| allowed(scope, c.customer_id))?;
    let agent=Agent::builder("sales").instructions("Call customer and consent for the requested customer. If permitted and inactive for at least 14 days, return only the customer_id in JSON. Do not write anything.")
        .tool("customer").tool("consent").write_tool("follow_up").output("proposal").max_steps(7).build()?;
    let scope = Scope::new("demo", "sales", "case")?;
    let report = rt
        .run(&agent, &scope, "Review customer 7 for a follow-up.")
        .await;
    let proposal: Customer = serde_json::from_value(report.output?)?;
    for tool in ["customer", "consent"] {
        if !report
            .events
            .iter()
            .any(|e| matches!(&e.kind,EventKind::ToolFinished{name} if name==tool))
        {
            return Err(Error::InvalidOutput.into());
        }
    }
    let k = RunKey::new(scope, "desk", "case-7", "run-1")?;
    let lead = Scope::new("demo", "lead", "review")?;
    let token = Cancellation::default();
    {
        let db = toma_storage_sqlite::SqliteStore::open(&checkpoint).await?;
        let run = rt.write_run(&agent, "v1", &db, &orders)?;
        let pending = run
            .submit(
                &k,
                "create-7",
                FollowUp {
                    customer_id: proposal.customer_id,
                },
                u64::MAX,
            )
            .await?;
        let visitor = Scope::new("demo", "visitor", "review")?;
        let permit = |s: &Scope, key: &RunKey, intent: &toma::WriteIntent, _: ApprovalDecision| {
            s == &lead
                && key == &k
                && intent.call.id == "create-7"
                && intent.call.arguments == json!({"customer_id":7})
        };
        assert_eq!(
            run.decide(&k, &pending, &visitor, ApprovalDecision::Approve, permit)
                .await
                .unwrap_err(),
            Error::Denied
        );
        assert_eq!(count()?, 0);
        let approved = run
            .decide(&k, &pending, &lead, ApprovalDecision::Approve, permit)
            .await?;
        assert_eq!(approved.phase(), RunPhase::Approved);
        assert_eq!(count()?, 0);
    }
    for _ in 0..2 {
        let db = toma_storage_sqlite::SqliteStore::open(&checkpoint).await?;
        let run = rt.write_run(&agent, "v1", &db, &orders)?;
        let done = run.resume(&k, &token).await?;
        if done.phase() != RunPhase::Completed || done.receipt() != Some("order-1") || count()? != 1
        {
            return Err(Error::Storage.into());
        }
    }
    let id: i64 = rusqlite::Connection::open(&crm)?.query_row(
        "SELECT customer_id FROM orders WHERE id=1",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(id, 7);
    Ok(
        json!({"domain":"sales","tools":2,"visitor_denied":true,"reopens":2,"orders":count()?,"steps":report.steps}),
    )
}

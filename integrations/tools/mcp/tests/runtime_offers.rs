//! A cached ToolSpec must not outlive the MCP binding offered to the model.
use futures_util::FutureExt;
use serde_json::json;
use std::{
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
};
use toma::{
    Agent, BudgetAccount, Cancellation, DeltaSink, Error, EventKind, ModelBudget,
    ModelCapabilities, ModelProvider, ModelRequest, Reply, Result, Runtime, Scope, StreamEnd,
    StreamSupport, TokenRates, ToolCall, Turn, async_trait,
};
use toma_mcp::{Client, Server};
use toma_mock::Echo;

fn owner() -> Scope {
    Scope::new("org", "reader", "session").unwrap()
}

fn client() -> Result<Arc<Client>> {
    let catalog = Server::new(|s, name| *s == owner() && name == "lookup").export(
        "lookup",
        "Reader only",
        Runtime::new(Echo),
        Agent::builder("private").build()?,
    )?;
    Arc::new(catalog).client("desk", owner())
}

fn agent() -> Agent {
    Agent::builder("support")
        .tool("desk__lookup")
        .build()
        .unwrap()
}

#[derive(Default, Clone)]
struct Probe(Arc<AtomicUsize>);

impl Probe {
    fn count(&self) -> usize {
        self.0.load(SeqCst)
    }
    fn inspect(&self, request: &ModelRequest<'_>) {
        self.0.fetch_add(1, SeqCst);
        assert_eq!(request.tools.len(), 1);
        assert_eq!(request.tools[0].name, "desk__lookup");
    }
}

#[async_trait]
impl ModelProvider for Probe {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    fn stream_support(&self) -> StreamSupport {
        StreamSupport::TextAndTools
    }
    fn max_output_tokens(&self) -> Option<NonZeroU32> {
        NonZeroU32::new(4)
    }

    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply> {
        self.inspect(&request);
        if matches!(request.history.last(),Some(Turn::User(s)) if s=="lookup") {
            return Ok(Reply::Call(ToolCall {
                id: "call-1".into(),
                name: "desk__lookup".into(),
                arguments: json!({"input":"case"}),
            }));
        }
        Ok(Reply::Final(json!("ok")))
    }
    async fn stream(
        &self,
        request: ModelRequest<'_>,
        sink: &mut dyn DeltaSink,
    ) -> Result<StreamEnd> {
        self.inspect(&request);
        sink.push("ok").await?;
        Ok(StreamEnd::Text)
    }
}

async fn registered(client: &Arc<Client>, probe: &Probe) -> Result<Runtime> {
    let tool = client.discover().await?.pop().unwrap();
    Runtime::new(probe.clone()).tool(tool)
}

// The local server has no pending I/O during discovery. Trigger a refresh at
// a deterministic boundary without waiting or spinning in a host callback.
fn refresh_now(client: &Arc<Client>) {
    assert_eq!(client.refresh().now_or_never().unwrap().unwrap().len(), 1);
}

#[tokio::test]
async fn wrong_scope_cannot_offer_cached_definitions_or_consume_model_budget() -> Result<()> {
    let probe = Probe::default();
    let estimates = Arc::new(AtomicUsize::new(0));
    let seen = estimates.clone();
    let rt = registered(&client()?, &probe)
        .await?
        .token_counter("default", 100, 8, move |_| {
            seen.fetch_add(1, SeqCst);
            Ok(3)
        })?;
    for scope in [
        Scope::new("other", "reader", "session")?,
        Scope::new("org", "guest", "session")?,
        Scope::new("org", "reader", "other")?,
    ] {
        assert_eq!(
            rt.run(&agent(), &scope, "hi").await.output,
            Err(Error::Denied)
        );
    }
    assert_eq!(probe.count(), 0);
    assert_eq!(estimates.load(SeqCst), 0);
    assert_eq!(rt.run(&agent(), &owner(), "hi").await.output?, json!("ok"));
    assert_eq!(probe.count(), 1);
    Ok(())
}

#[tokio::test]
async fn rebuilt_runtime_can_offer_fresh_handles_but_the_previous_one_cannot() -> Result<()> {
    let probe = Probe::default();
    let client = client()?;
    let old = registered(&client, &probe).await?;
    let current = registered(&client, &probe).await?;
    assert_eq!(
        old.run(&agent(), &owner(), "hi").await.output,
        Err(Error::Denied)
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let report = old
        .run_stream(&agent(), &owner(), "hi", &Cancellation::default(), tx)
        .await;
    assert_eq!(report.output, Err(Error::Denied));
    assert!(rx.recv().await.is_none());
    assert_eq!(probe.count(), 0);
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    assert_eq!(
        current
            .run_stream(&agent(), &owner(), "hi", &Cancellation::default(), tx)
            .await
            .output?,
        json!("ok")
    );
    assert_eq!(rx.recv().await.unwrap().text.as_deref(), Some("ok"));
    assert_eq!(probe.count(), 1);
    Ok(())
}

#[tokio::test]
async fn each_model_turn_rechecks_the_catalog_after_a_tool_result() -> Result<()> {
    let probe = Probe::default();
    let client = client()?;
    let rt = registered(&client, &probe).await?.observe(move |event| {
        if matches!(event.kind, EventKind::ToolFinished { .. }) {
            refresh_now(&client);
        }
    });
    let report = rt.run(&agent(), &owner(), "lookup").await;
    assert_eq!(report.output, Err(Error::Denied));
    assert_eq!(probe.count(), 1);
    assert!(
        report
            .events
            .iter()
            .any(|e| matches!(e.kind, EventKind::ToolFinished { .. }))
    );
    Ok(())
}

#[tokio::test]
async fn refresh_before_and_after_reservation_preserves_accounting_without_model_io() -> Result<()>
{
    let one = ModelBudget {
        tokens: 7,
        cost_units: 26,
    };
    for after in [false, true] {
        let budget = BudgetAccount::new(owner(), one)?;
        let shared = budget.clone();
        let probe = Probe::default();
        let client = client()?;
        let rt = registered(&client, &probe)
            .await?
            .token_counter("default", 100, 8, |_| Ok(3))?
            .model_meter(
                "default",
                TokenRates {
                    input: 2,
                    output: 5,
                },
                move |_| Some(shared.clone()),
            )?
            .observe(move |event| {
                if matches!(
                    (&event.kind, after),
                    (EventKind::TokensEstimated { .. }, false)
                        | (EventKind::ModelReserved { .. }, true)
                ) {
                    refresh_now(&client);
                }
            });
        assert_eq!(
            rt.run(&agent(), &owner(), "hi").await.output,
            Err(Error::Denied)
        );
        assert_eq!(probe.count(), 0);
        assert_eq!(
            budget.remaining()?,
            if after {
                ModelBudget {
                    tokens: 0,
                    cost_units: 0,
                }
            } else {
                one
            }
        );
    }
    Ok(())
}

#[tokio::test]
async fn refresh_after_estimate_stops_unmetered_stream_before_delivery() -> Result<()> {
    let probe = Probe::default();
    let client = client()?;
    let rt = registered(&client, &probe)
        .await?
        .token_counter("default", 100, 8, |_| Ok(3))?
        .observe(move |event| {
            if matches!(event.kind, EventKind::TokensEstimated { .. }) {
                refresh_now(&client);
            }
        });
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let report = rt
        .run_stream(&agent(), &owner(), "hi", &Cancellation::default(), tx)
        .await;
    assert_eq!(report.output, Err(Error::Denied));
    assert!(
        report
            .events
            .iter()
            .any(|e| matches!(e.kind, EventKind::TokensEstimated { .. }))
    );
    assert!(rx.recv().await.is_none());
    assert_eq!(probe.count(), 0);
    Ok(())
}

//! Deterministic list changes. The fixture can stop on a page or in a call.
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::sync::Notify;
use toma::{DynTool, Error, Result, Scope, async_trait};
use toma_mcp::{Client, Transport};

#[derive(Default)]
struct State {
    pages: Mutex<VecDeque<Value>>,
    lists: AtomicUsize,
    calls: AtomicUsize,
    listing: Notify,
    calling: Notify,
    finish_page: Notify,
    finish_call: Notify,
}

struct Peer(Arc<State>);

#[async_trait]
impl Transport for Peer {
    async fn exchange(&self, request: Value) -> Result<Value> {
        let params = &request["params"];
        let state = &self.0;
        let result = match request["method"].as_str() {
            Some("tools/list") => {
                state.lists.fetch_add(1, SeqCst);
                let page = state
                    .pages
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected scan");
                if let Some(cursor) = params.get("cursor") {
                    assert_eq!(cursor, "next");
                }
                if page.is_null() {
                    state.listing.notify_one();
                    state.finish_page.notified().await;
                    empty()
                } else {
                    page
                }
            }
            Some("tools/call") => {
                state.calls.fetch_add(1, SeqCst);
                assert_eq!(params["name"], "lookup");
                let value = &params["arguments"]["key"];
                if value == "wait" {
                    state.calling.notify_one();
                    state.finish_call.notified().await;
                }
                let answer = if value == "wrong" {
                    json!(42)
                } else {
                    value.clone()
                };
                json!({"resultType":"complete","content":[],"structuredContent":{"key":answer}})
            }
            _ => panic!("unsupported method"),
        };
        Ok(json!({"jsonrpc":"2.0", "id":request["id"], "result":result}))
    }
}

fn scope() -> Scope {
    Scope::new("org", "operator", "case").unwrap()
}

fn empty() -> Value {
    json!({"resultType":"complete", "tools":[]})
}

fn page(kind: &str) -> Value {
    let schema = json!({"type":"object","properties":{"key":{"type":kind}},
        "required":["key"],"additionalProperties":false});
    json!({"resultType":"complete","tools":[{"name":"lookup","description":"Find a record",
        "inputSchema":schema, "outputSchema":schema}]})
}

fn more(mut page: Value) -> Value {
    page["nextCursor"] = json!("next");
    page
}

fn fixture(pages: impl IntoIterator<Item = Value>) -> (Arc<Client>, Arc<State>) {
    let state = Arc::new(State::default());
    state.pages.lock().unwrap().extend(pages);
    (Client::new("crm", Peer(state.clone())).unwrap(), state)
}

#[tokio::test]
async fn removed_tool_never_dispatches_even_if_the_same_name_returns() -> Result<()> {
    let (client, state) = fixture([page("string"), empty(), page("string")]);
    let old = client.discover().await?.pop().unwrap();
    assert!(client.discover().await?.is_empty());
    assert_eq!(
        old.call(&scope(), json!({"key":"x"})).await,
        Err(Error::Denied)
    );
    assert_eq!(old.spec(), Err(Error::Denied));
    let current = client.discover().await?.pop().unwrap();
    assert_eq!(
        old.call(&scope(), json!({"key":"x"})).await,
        Err(Error::Denied)
    );
    current.call(&scope(), json!({"key":"x"})).await?;
    assert_eq!(state.calls.load(SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn invalid_second_page_never_keeps_the_old_authorization() -> Result<()> {
    let (client, state) = fixture([page("string"), more(page("integer")), page("integer")]);
    let old = client.discover().await?.pop().unwrap();
    assert_eq!(client.discover().await.err(), Some(Error::Protocol));
    assert_eq!(
        old.call(&scope(), json!({"key":"x"})).await,
        Err(Error::Denied)
    );
    assert_eq!(state.calls.load(SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn refresh_ends_an_outstanding_call_without_waiting_for_remote_io() -> Result<()> {
    let (client, state) = fixture([page("string"), empty()]);
    let old = client.discover().await?.pop().unwrap();
    let actor = scope();
    let mut pending = Box::pin(old.call(&actor, json!({"key":"wait"})));
    tokio::select! {
        _ = state.calling.notified() => {},
        result = &mut pending => panic!("call finished early: {result:?}"),
    }
    assert!(client.discover().await?.is_empty());
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), pending)
            .await
            .unwrap(),
        Err(Error::Denied)
    );
    assert_eq!(state.calls.load(SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn new_pages_replace_both_schemas_and_even_unchanged_handles_expire() -> Result<()> {
    let (client, state) = fixture([
        page("integer"),
        more(empty()),
        page("string"),
        page("string"),
    ]);
    let first = client.discover().await?.pop().unwrap();
    let actor = scope();
    first.call(&actor, json!({"key":7})).await?;
    let second = client.refresh().await?.pop().unwrap();
    assert_eq!(first.spec(), Err(Error::Denied));
    assert_eq!(
        first.call(&actor, json!({"key":7})).await,
        Err(Error::Denied)
    );
    assert_eq!(
        second.call(&actor, json!({"key":7})).await,
        Err(Error::InvalidInput)
    );
    assert_eq!(state.calls.load(SeqCst), 1);
    assert_eq!(
        second.call(&actor, json!({"key":"wrong"})).await,
        Err(Error::Protocol)
    );
    let ok = second.call(&actor, json!({"key":"one"})).await?;
    assert_eq!(ok["structuredContent"], json!({"key":"one"}));
    let third = client.refresh().await?.pop().unwrap();
    assert_eq!(second.spec(), Err(Error::Denied));
    assert_eq!(third.spec()?.name, "crm__lookup");
    assert_eq!(state.lists.load(SeqCst), 4);
    assert_eq!(state.calls.load(SeqCst), 3);
    Ok(())
}

#[tokio::test]
async fn only_one_scan_can_run_and_cancelling_it_cannot_restore_old_handles() -> Result<()> {
    let (client, state) = fixture([
        page("string"),
        more(page("integer")),
        Value::Null,
        page("string"),
    ]);
    let old = client.discover().await?.pop().unwrap();
    let mut pending = Box::pin(client.refresh());
    tokio::select! {
        _ = state.listing.notified() => {},
        _ = &mut pending => panic!("expected a suspended second page"),
    }
    assert_eq!(state.lists.load(SeqCst), 3);
    assert_eq!(
        old.call(&scope(), json!({"key":"x"})).await,
        Err(Error::Denied)
    );
    assert_eq!(client.refresh().await.err(), Some(Error::Conflict));
    assert_eq!(client.discover().await.err(), Some(Error::Conflict));
    assert_eq!(state.lists.load(SeqCst), 3);
    drop(pending);
    assert_eq!(old.spec(), Err(Error::Denied));
    let new = client.refresh().await?.pop().unwrap();
    assert_eq!(old.spec(), Err(Error::Denied));
    new.call(&scope(), json!({"key":"x"})).await?;
    assert_eq!(state.calls.load(SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn late_results_stay_private_and_unrelated_clients_keep_their_handles() -> Result<()> {
    let (client, state) = fixture([page("string"), Value::Null]);
    let (other, other_state) = fixture([page("string")]);
    let old = client.discover().await?.pop().unwrap();
    let unrelated = other.discover().await?.pop().unwrap();
    let actor = scope();
    let mut call = Box::pin(old.call(&actor, json!({"key":"wait"})));
    tokio::select! {
        _ = state.calling.notified() => {},
        _ = &mut call => panic!("call finished early"),
    }
    let mut refresh = Box::pin(client.refresh());
    tokio::select! {
        _ = state.listing.notified() => {},
        _ = &mut refresh => panic!("list finished early"),
    }
    state.finish_call.notify_one();
    assert_eq!(call.await, Err(Error::Denied));
    assert_eq!(old.spec(), Err(Error::Denied));
    unrelated.call(&actor, json!({"key":"ok"})).await?;
    state.finish_page.notify_one();
    assert!(refresh.await?.is_empty());
    assert_eq!(state.calls.load(SeqCst), 1);
    assert_eq!(other_state.calls.load(SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn broken_new_contract_does_not_enable_any_part_of_the_scan() -> Result<()> {
    let mut malformed = page("string");
    malformed["tools"][0]["name"] = json!("second");
    malformed["tools"][0]["outputSchema"] = json!({"type":"object","required":1});
    let (client, state) = fixture([page("string"), more(page("integer")), malformed, empty()]);
    let old = client.discover().await?.pop().unwrap();
    assert_eq!(client.refresh().await.err(), Some(Error::Protocol));
    assert_eq!(
        old.call(&scope(), json!({"key":"x"})).await,
        Err(Error::Denied)
    );
    assert!(client.refresh().await?.is_empty());
    assert_eq!(state.calls.load(SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn a_refresh_inside_transport_poll_suppresses_even_an_immediate_reply() -> Result<()> {
    use std::sync::{OnceLock, Weak};
    struct Reentrant(Arc<OnceLock<Weak<Client>>>);
    #[async_trait]
    impl Transport for Reentrant {
        async fn exchange(&self, request: Value) -> Result<Value> {
            let result = if request["method"] == "tools/list" {
                page("string")
            } else {
                let client = self.0.get().unwrap().upgrade().unwrap();
                client.refresh().await?;
                json!({"resultType":"complete","content":[],"structuredContent":{"key":"private"}})
            };
            Ok(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
        }
    }
    let link = Arc::new(OnceLock::new());
    let client = Client::new("crm", Reentrant(link.clone()))?;
    link.set(Arc::downgrade(&client)).unwrap();
    let old = client.discover().await?.pop().unwrap();
    assert_eq!(
        old.call(&scope(), json!({"key":"x"})).await,
        Err(Error::Denied)
    );
    Ok(())
}

#[path = "refresh/review.rs"]
mod review;

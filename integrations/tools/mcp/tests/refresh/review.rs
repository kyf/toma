use super::*;
use std::collections::BTreeMap;
use toma_mcp::CatalogChange::{Added, Modified, Removed};

fn named(name: &str) -> Value {
    let mut tool = page("string")["tools"][0].take();
    tool["name"] = json!(name);
    tool
}

fn list(tools: Vec<Value>) -> Value {
    json!({"resultType":"complete", "tools":tools})
}

#[tokio::test]
async fn compares_all_qualified_names_across_pages_without_executing_tools() -> Result<()> {
    let mut changed = named("lookup");
    changed["description"] = json!("Updated");
    changed["inputSchema"] = json!({"type":"object","required":["x"]});
    changed["outputSchema"] = json!({"type":"object"});
    let (client, state) = fixture([
        list(vec![named("old"), named("lookup"), named("same")]),
        more(list(vec![named("same"), named("new")])),
        list(vec![changed]),
    ]);
    let (baseline, old) = client.refresh_for_review().await?.accept()?;
    let next = client.refresh_for_review().await?;
    assert_eq!(
        next.changes_since(&baseline)?,
        BTreeMap::from([
            (
                "crm__lookup".into(),
                Modified {
                    description: true,
                    input_schema: true,
                    output_schema: true
                }
            ),
            ("crm__new".into(), Added),
            ("crm__old".into(), Removed),
        ])
    );
    assert_eq!(
        baseline.entries()["crm__lookup"].description,
        "Find a record"
    );
    let entry = &next.entries()["crm__lookup"];
    assert_eq!(entry.description, "Updated");
    assert_eq!(entry.input_schema["required"][0], "x");
    assert_eq!(
        entry.output_schema.as_ref().unwrap(),
        &json!({"type":"object"})
    );
    assert!(old.iter().all(|t| t.spec() == Err(Error::Denied)));
    assert_eq!(state.lists.load(SeqCst), 3);
    assert_eq!(state.calls.load(SeqCst), 0);
    // Dropping a candidate leaves the accepted baseline alone and grants nothing.
    drop(next);
    assert_eq!(
        old[1].call(&scope(), json!({"key":"x"})).await,
        Err(Error::Denied)
    );
    assert_eq!(state.calls.load(SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn distinguishes_description_input_and_optional_output_changes() -> Result<()> {
    let original = named("lookup");
    let mut description = original.clone();
    description["description"] = json!("Changed");
    let mut input = original.clone();
    input["inputSchema"] = json!({"type":"object"});
    let mut output = original.clone();
    output["outputSchema"] = json!({"type":"object"});
    let mut missing = original.clone();
    missing.as_object_mut().unwrap().remove("outputSchema");
    let (client, _) = fixture(
        [
            original.clone(),
            description,
            input,
            output,
            missing,
            original,
        ]
        .map(|item| list(vec![item])),
    );
    let (baseline, _) = client.refresh_for_review().await?.accept()?;
    for (description, input_schema, output_schema) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let candidate = client.refresh_for_review().await?;
        assert_eq!(
            candidate.changes_since(&baseline)?,
            BTreeMap::from([(
                "crm__lookup".into(),
                Modified {
                    description,
                    input_schema,
                    output_schema
                }
            )])
        );
    }
    let removed = client.refresh_for_review().await?;
    assert!(removed.entries()["crm__lookup"].output_schema.is_none());
    let only_output = BTreeMap::from([(
        "crm__lookup".into(),
        Modified {
            description: false,
            input_schema: false,
            output_schema: true,
        },
    )]);
    assert_eq!(removed.changes_since(&baseline)?, only_output);
    let (without, _) = removed.accept()?;
    let restored = client.refresh_for_review().await?;
    assert_eq!(restored.changes_since(&without)?, only_output);
    assert!(restored.changes_since(&baseline)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn unchanged_review_releases_fresh_handles_only_after_host_selection() -> Result<()> {
    let (client, state) = fixture([
        list(vec![named("lookup"), named("other")]),
        list(vec![named("other"), named("lookup")]),
    ]);
    let (baseline, old) = client.refresh_for_review().await?.accept()?;
    let candidate = client.refresh_for_review().await?;
    assert!(candidate.changes_since(&baseline)?.is_empty());
    assert_eq!(old[0].spec(), Err(Error::Denied));
    assert_eq!(state.calls.load(SeqCst), 0);
    let (_, tools) = candidate.accept()?;
    let selected = tools
        .into_iter()
        .find(|t| t.spec().unwrap().name == "crm__lookup")
        .unwrap();
    selected.call(&scope(), json!({"key":"hello"})).await?;
    assert_eq!(state.calls.load(SeqCst), 1);
    assert_eq!(state.lists.load(SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn same_namespace_different_client_cannot_supply_a_baseline_even_when_empty() -> Result<()> {
    let (first, _) = fixture([empty()]);
    let (second, _) = fixture([empty()]);
    let (baseline, _) = first.refresh_for_review().await?.accept()?;
    let weak = Arc::downgrade(&first);
    drop(first);
    assert!(weak.upgrade().is_none());
    let candidate = second.refresh_for_review().await?;
    assert_eq!(candidate.changes_since(&baseline), Err(Error::Denied));
    assert!(candidate.accept()?.1.is_empty());
    Ok(())
}

#[tokio::test]
async fn failed_or_cancelled_rescan_invalidates_pending_reviews_including_empty_ones() -> Result<()>
{
    let (client, state) = fixture([
        page("string"),
        page("string"),
        more(page("string")),
        page("string"),
        empty(),
        Value::Null,
        empty(),
    ]);
    let (baseline, _) = client.refresh_for_review().await?.accept()?;
    let candidate = client.refresh_for_review().await?;
    assert_eq!(
        client.refresh_for_review().await.err(),
        Some(Error::Protocol)
    );
    assert_eq!(candidate.changes_since(&baseline), Err(Error::Denied));
    assert_eq!(candidate.accept().err(), Some(Error::Denied));

    let none = client.refresh_for_review().await?;
    let mut scan = Box::pin(client.refresh());
    tokio::select! {
        _ = state.listing.notified() => {},
        _ = &mut scan => panic!("expected a suspended scan"),
    }
    assert_eq!(
        client.refresh_for_review().await.err(),
        Some(Error::Conflict)
    );
    drop(scan);
    assert_eq!(none.accept().err(), Some(Error::Denied));
    let empty = client.refresh_for_review().await?;
    assert_eq!(
        empty.changes_since(&baseline)?,
        BTreeMap::from([("crm__lookup".into(), Removed)])
    );
    assert_eq!(state.calls.load(SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn ordinary_discovery_also_supersedes_an_identical_pending_review() -> Result<()> {
    let (client, state) = fixture([page("string"), page("string"), page("string")]);
    let (baseline, _) = client.refresh_for_review().await?.accept()?;
    let pending = client.refresh_for_review().await?;
    assert!(pending.changes_since(&baseline)?.is_empty());
    let tools = client.discover().await?;
    assert_eq!(pending.changes_since(&baseline), Err(Error::Denied));
    assert_eq!(pending.accept().err(), Some(Error::Denied));
    assert_eq!(tools[0].spec()?.name, "crm__lookup");
    assert_eq!(state.calls.load(SeqCst), 0);
    Ok(())
}

#[test]
fn invalid_host_scope_is_rejected_before_scanning() {
    let state = Arc::new(State::default());
    for bad in ["\noperator".to_owned(), "x".repeat(257), String::new()] {
        let mut owner = scope();
        owner.subject = bad;
        assert_eq!(
            Client::scoped("crm", Peer(state.clone()), owner).err(),
            Some(Error::InvalidInput)
        );
    }
    assert_eq!(state.lists.load(SeqCst), 0);
}

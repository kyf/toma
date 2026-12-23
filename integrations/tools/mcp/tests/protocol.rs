use serde_json::{Value, json};
use toma::{DynTool, Error, Result, Scope, async_trait};
use toma_mcp::{Client, Http, Transport, VERSION};

struct Fixture(&'static str);
#[async_trait]
impl Transport for Fixture {
    async fn exchange(&self, request: Value) -> Result<Value> {
        let params = &request["params"];
        assert_eq!(
            params["_meta"]["io.modelcontextprotocol/protocolVersion"],
            VERSION
        );
        assert_eq!(request["jsonrpc"], "2.0");
        let result = match request["method"].as_str().unwrap() {
            "tools/list" if self.0 == "cursor" => {
                json!({"resultType":"complete","tools":[],"nextCursor":"loop"})
            }
            "tools/list" if params["cursor"].is_null() => {
                json!({"resultType":"complete","tools":[],"nextCursor":"two"})
            }
            "tools/list" => {
                assert_eq!(params["cursor"], "two");
                json!({"resultType":"complete","tools":[{"name":"balance","inputSchema":{"type":"object"}}]})
            }
            "tools/call" => {
                assert_eq!(params["name"], "balance");
                assert_eq!(params["arguments"], json!({"id":1}));
                json!({"resultType":"complete","content":[{"type":"text","text":"100"}],"isError":self.0=="failed"})
            }
            _ => return Err(Error::Protocol),
        };
        let id = if self.0 == "bad-id" {
            json!(999)
        } else {
            request["id"].clone()
        };
        Ok(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
}

#[tokio::test]
async fn pages_namespaces_and_calls() {
    let client = Client::new("finance", Fixture("ok")).unwrap();
    let tools = client.discover().await.unwrap();
    assert_eq!(tools[0].spec().unwrap().name, "finance__balance");
    let result = tools[0]
        .call(&Scope::new("org", "user", "s").unwrap(), json!({"id":1}))
        .await
        .unwrap();
    assert_eq!(result["content"][0]["text"], "100");
}

#[tokio::test]
async fn protocol_and_application_errors_are_not_success() {
    for mode in ["bad-id", "cursor"] {
        assert!(matches!(
            Client::new("finance", Fixture(mode))
                .unwrap()
                .discover()
                .await,
            Err(Error::Protocol)
        ));
    }
    let tools = Client::new("finance", Fixture("failed"))
        .unwrap()
        .discover()
        .await
        .unwrap();
    assert_eq!(
        tools[0]
            .call(&Scope::new("org", "user", "s").unwrap(), json!({"id":1}))
            .await,
        Err(Error::Tool)
    );
}
#[test]
fn insecure_endpoints_are_not_accepted() {
    assert!(Http::new("http://example.org/mcp").is_err());
    assert!(Http::new("https://user:pass@example.org/mcp").is_err());
}

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
struct SchemaFixture {
    input: Value,
    output: Value,
    calls: Arc<AtomicUsize>,
}
#[async_trait]
impl Transport for SchemaFixture {
    async fn exchange(&self, request: Value) -> Result<Value> {
        let result = if request["method"] == "tools/list" {
            json!({"resultType":"complete","tools":[{
              "name":"read","inputSchema":self.input,
              "outputSchema":{"type":"object","properties":{"total":{"type":"integer"}},"required":["total"],"additionalProperties":false}
            }]})
        } else {
            self.calls.fetch_add(1, Ordering::Relaxed);
            json!({"resultType":"complete","_meta":{"private":"omit"},"content":[],"structuredContent":self.output})
        };
        Ok(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
    }
}
#[tokio::test]
async fn validates_before_dispatch_and_preserves_only_business_result() {
    let input = json!({"type":"object","required":["customer"],"additionalProperties":false,
      "$defs":{"id":{"type":"integer","minimum":1}},
      "properties":{"customer":{"$ref":"#/$defs/id"}}});
    let calls = Arc::new(AtomicUsize::new(0));
    let client = Client::new(
        "crm",
        SchemaFixture {
            input,
            output: json!({"total":42}),
            calls: calls.clone(),
        },
    )
    .unwrap();
    let tool = client.discover().await.unwrap().pop().unwrap();
    let scope = Scope::new("org", "user", "s").unwrap();
    for args in [
        json!({}),
        json!({"customer":0}),
        json!({"customer":"1"}),
        json!({"customer":1,"role":"admin"}),
    ] {
        assert_eq!(tool.call(&scope, args).await, Err(Error::InvalidInput));
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let result = tool.call(&scope, json!({"customer":1})).await.unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(result["structuredContent"]["total"], 42);
    assert!(result.get("_meta").is_none());
}
#[tokio::test]
async fn malformed_or_external_schema_is_rejected_at_discovery() {
    for input in [
        json!({"type":"object","required":true}),
        json!({"type":"object","$ref":"https://example.invalid/schema"}),
        json!({"type":"object","$ref":"file:///unused.json"}),
        json!({"type":"object","$schema":"https://example.invalid/dialect"}),
    ] {
        let client = Client::new(
            "crm",
            SchemaFixture {
                input,
                output: Value::Null,
                calls: Arc::default(),
            },
        )
        .unwrap();
        assert!(matches!(client.discover().await, Err(Error::Protocol)));
    }
}
#[tokio::test]
async fn rejects_unexpected_structured_results() {
    let client = Client::new(
        "crm",
        SchemaFixture {
            input: json!({"type":"object"}),
            output: json!({"total":"42"}),
            calls: Arc::default(),
        },
    )
    .unwrap();
    let tool = client.discover().await.unwrap().pop().unwrap();
    assert_eq!(
        tool.call(&Scope::new("org", "u", "s").unwrap(), json!({}))
            .await,
        Err(Error::Protocol)
    );
}

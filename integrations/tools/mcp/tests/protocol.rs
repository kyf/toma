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

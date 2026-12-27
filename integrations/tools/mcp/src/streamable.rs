//! Request-scoped Streamable HTTP. No callbacks, subscription streams or reconnects.
use crate::{LIMIT, Transport, VERSION, validate_response};
use async_trait::async_trait;
use serde_json::Value;
use std::time::Duration;
use toma_core::{Error, Result};

/// Host-configured HTTPS endpoint. Never take this URL from a model.
pub struct Http {
    client: reqwest::Client,
    url: reqwest::Url,
    authorization: Option<http::HeaderValue>,
}

impl Http {
    pub fn new(endpoint: &str) -> Result<Self> {
        let url = reqwest::Url::parse(endpoint).map_err(|_| Error::Config("MCP URL".into()))?;
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::Denied);
        }
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| Error::Tool)?;
        Ok(Self {
            client,
            url,
            authorization: None,
        })
    }

    /// Bind a host-supplied token and caller scope together. Do not reuse
    /// a credential for multiple identities or accept it from model input.
    pub fn authenticated(
        self,
        namespace: &str,
        scope: toma_core::Scope,
        token: &str,
    ) -> Result<std::sync::Arc<crate::Client>> {
        if !crate::server::valid_scope(&scope) {
            return Err(Error::InvalidInput);
        }
        crate::Client::build(namespace, self.with_token(token)?, Some(scope))
    }

    pub(crate) fn with_token(mut self, token: &str) -> Result<Self> {
        if !crate::endpoint::valid_token(token) {
            return Err(Error::InvalidInput);
        }
        let mut header = http::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| Error::InvalidInput)?;
        header.set_sensitive(true);
        self.authorization = Some(header);
        Ok(self)
    }

    pub(crate) fn build(&self, request: &Value) -> Result<reqwest::Request> {
        let method = request["method"].as_str().ok_or(Error::Protocol)?;
        if request["jsonrpc"] != "2.0"
            || request["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] != VERSION
            || !matches!(method, "tools/list" | "tools/call")
        {
            return Err(Error::Protocol);
        }
        let body = serde_json::to_vec(request).map_err(|_| Error::Protocol)?;
        if body.len() > LIMIT {
            return Err(Error::InvalidInput);
        }
        let mut builder = self
            .client
            .post(self.url.clone())
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", VERSION)
            .header("Mcp-Method", method)
            .body(body);
        if let Some(header) = &self.authorization {
            builder = builder.header(http::header::AUTHORIZATION, header.clone());
        }
        if method == "tools/call" {
            let name = request["params"]["name"].as_str().ok_or(Error::Protocol)?;
            if !crate::valid_name(name) || name.len() > 64 {
                return Err(Error::Protocol);
            }
            builder = builder.header("Mcp-Name", name);
        }
        builder.build().map_err(|_| Error::Protocol)
    }
}

fn map_http_error(err: reqwest::Error) -> Error {
    if err.is_timeout() {
        Error::Timeout
    } else {
        Error::Tool
    }
}

#[async_trait]
impl Transport for Http {
    async fn exchange(&self, request: Value) -> Result<Value> {
        let id = request["id"].as_u64().ok_or(Error::Protocol)?;
        let reply = self
            .client
            .execute(self.build(&request)?)
            .await
            .map_err(map_http_error)?;
        decode(reply, id).await
    }
}

pub(crate) async fn decode(mut reply: reqwest::Response, id: u64) -> Result<Value> {
    if reply.status() != reqwest::StatusCode::OK
        || reply.headers().get_all("content-type").iter().count() != 1
    {
        return Err(Error::Protocol);
    }
    let mime = reply.headers()["content-type"]
        .to_str()
        .map_err(|_| Error::Protocol)?
        .split(';')
        .next()
        .unwrap_or_default()
        .trim();
    if mime.eq_ignore_ascii_case("text/event-stream") {
        let mut events = Events::default();
        while let Some(chunk) = reply.chunk().await.map_err(map_http_error)? {
            if let Some(message) = events.push(&chunk, id)? {
                return Ok(message);
            }
        }
        // End-of-stream without a blank-line-terminated response is ambiguous.
        return Err(Error::Protocol);
    }
    if !mime.eq_ignore_ascii_case("application/json") {
        return Err(Error::Protocol);
    }
    let mut buf = Vec::new();
    while let Some(chunk) = reply.chunk().await.map_err(map_http_error)? {
        if chunk.len() > LIMIT - buf.len() {
            return Err(Error::Protocol);
        }
        buf.extend_from_slice(&chunk);
    }
    let message = serde_json::from_slice(&buf).map_err(|_| Error::Protocol)?;
    validate_response(&message, id)?;
    Ok(message)
}

#[derive(Default)]
struct Events {
    received: usize,
    line: Vec<u8>,
    data: String,
    after_cr: bool,
    started: bool,
}

impl Events {
    fn push(&mut self, bytes: &[u8], id: u64) -> Result<Option<Value>> {
        for &byte in bytes {
            self.received += 1;
            if self.received > LIMIT {
                return Err(Error::Protocol);
            }
            if std::mem::take(&mut self.after_cr) && byte == b'\n' {
                continue;
            }
            if byte != b'\n' && byte != b'\r' {
                self.line.push(byte);
                continue;
            }
            self.after_cr = byte == b'\r';
            let mut line = std::str::from_utf8(&self.line).map_err(|_| Error::Protocol)?;
            if !self.started {
                line = line.strip_prefix('\u{feff}').unwrap_or(line);
                self.started = true;
            }
            if line.is_empty() && !self.data.is_empty() {
                let msg: Value = serde_json::from_str(&self.data).map_err(|_| Error::Protocol)?;
                self.data.clear();
                if msg.get("method").is_none() {
                    validate_response(&msg, id)?;
                    return Ok(Some(msg));
                }
                crate::discard_notification(&msg)?;
            } else if let Some(data) = line.strip_prefix("data:") {
                self.data.push_str(data.strip_prefix(' ').unwrap_or(data));
                self.data.push('\n');
            } else if line == "data" {
                self.data.push('\n');
            }
            // Comments, event names and other SSE fields carry no RPC data.
            self.line.clear();
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Client;
    use serde_json::json;
    use toma_core::Scope;
    use toma_tool::DynTool;

    fn fixture(status: u16, mime: &str, body: impl Into<String>) -> reqwest::Response {
        http::Response::builder()
            .status(status)
            .header("content-type", mime)
            .body(body.into())
            .unwrap()
            .into()
    }

    #[tokio::test]
    async fn authenticated_request_keeps_the_bearer_sensitive_and_out_of_the_body() -> Result<()> {
        let http = Http::new("https://desk.invalid/mcp")?.with_token("sample-token")?;
        let req = http.build(&json!({"jsonrpc":"2.0","id":4,"method":"tools/list",
            "params":{"_meta":{"io.modelcontextprotocol/protocolVersion":VERSION}}}))?;
        let header = &req.headers()["authorization"];
        assert!(header.is_sensitive());
        assert_eq!(header, "Bearer sample-token");
        assert!(!format!("{req:?}").contains("sample-token"));
        assert!(
            !std::str::from_utf8(req.body().unwrap().as_bytes().unwrap())
                .unwrap()
                .contains("sample-token")
        );
        Ok(())
    }

    struct Offline(Http);
    #[async_trait]
    impl Transport for Offline {
        async fn exchange(&self, request: Value) -> Result<Value> {
            let outgoing = self.0.build(&request)?;
            assert_eq!(outgoing.method(), "POST");
            assert_eq!(outgoing.url().as_str(), "https://example.invalid/mcp");
            let headers = outgoing.headers();
            assert_eq!(headers["content-type"], "application/json");
            assert_eq!(headers["accept"], "application/json, text/event-stream");
            assert_eq!(headers["Mcp-Protocol-Version"], VERSION);
            assert_eq!(headers["Mcp-Method"], request["method"].as_str().unwrap());
            let payload: Value =
                serde_json::from_slice(outgoing.body().unwrap().as_bytes().unwrap()).unwrap();
            assert_eq!(payload, request);
            let id = request["id"].as_u64().unwrap();
            let reply = if request["method"] == "tools/list" {
                assert!(!headers.contains_key("Mcp-Name"));
                let list = json!({"jsonrpc":"2.0","id":id,"result":{
                    "resultType":"complete","tools":[{"name":"lookup","inputSchema":{"type":"object"}}]
                }});
                fixture(200, "Application/JSON; charset=utf-8", list.to_string())
            } else {
                assert_eq!(headers["Mcp-Name"], "lookup");
                let notification = json!({"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info","data":"PRIVATE"}});
                let message = json!({"jsonrpc":"2.0","id":id,"result":{
                    "resultType":"complete","content":[{"type":"text","text":"完成"}]
                }});
                fixture(
                    200,
                    "text/event-stream; charset=utf-8",
                    format!(": keepalive\n\ndata: {notification}\n\ndata: {message}\n\n"),
                )
            };
            decode(reply, id).await
        }
    }

    #[tokio::test]
    async fn post_metadata_discovery_and_scoped_sse_result() {
        let http = Http::new("https://example.invalid/mcp").unwrap();
        let client = Client::new("host", Offline(http)).unwrap();
        let tool = client.discover().await.unwrap().pop().unwrap();
        let result = tool
            .call(
                &Scope::new("org", "user", "task").unwrap(),
                json!({"key":42}),
            )
            .await
            .unwrap();
        assert_eq!(result["content"][0]["text"], "完成");
        assert!(!result.to_string().contains("PRIVATE"));
    }

    #[test]
    fn split_unicode_bom_crlf_comments_progress_and_multiple_data_lines() {
        let progress = json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":1,"progress":2}});
        for newline in ["\n", "\r\n", "\r"] {
            let lines = [
                "\u{feff}: 正在处理".to_string(),
                String::new(),
                format!("data: {progress}"),
                String::new(),
                "event: message".into(),
                "data:{\"jsonrpc\":\"2.0\",\"id\":7,".into(),
                "data: \"result\":{\"text\":\"中文\"}}".into(),
                String::new(),
                String::new(),
            ]
            .join(newline);
            for size in [1, 2, 3, 17, 4096] {
                let mut events = Events::default();
                let msg = lines
                    .as_bytes()
                    .chunks(size)
                    .find_map(|chunk| events.push(chunk, 7).unwrap())
                    .unwrap();
                assert_eq!(msg["result"]["text"], "中文");
            }
        }
    }

    #[tokio::test]
    async fn incomplete_events_unsupported_messages_and_mixed_responses_fail() {
        for frame in [
            ": heartbeat\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n",
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{}}\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"sampling/createMessage\",\"params\":{}}\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"notifications/message\",\"result\":{}}\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{},\"error\":{}}\n\n",
            "data: [DONE]\n\n",
            "data: []\n\n",
        ] {
            assert_eq!(
                decode(fixture(200, "text/event-stream", frame), 1).await,
                Err(Error::Protocol)
            );
        }
        assert_eq!(
            Events::default().push(b"data:\xff\n\n", 1),
            Err(Error::Protocol)
        );
    }

    #[tokio::test]
    async fn rejects_ambiguous_mime_non_success_and_wrong_id() {
        let json = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        for (status, mime, expected) in [
            (200, "text/plain", 1),
            (200, "application/json", 2),
            (302, "application/json", 1),
            (202, "application/json", 1),
            (500, "application/json", 1),
        ] {
            assert_eq!(
                decode(fixture(status, mime, json), expected).await,
                Err(Error::Protocol)
            );
        }
        let mut duplicate = fixture(200, "application/json", json);
        duplicate
            .headers_mut()
            .append("content-type", "text/event-stream".parse().unwrap());
        assert_eq!(decode(duplicate, 1).await, Err(Error::Protocol));
    }

    #[tokio::test]
    async fn cumulative_wire_limit_includes_ignored_fields_and_comments() {
        let mut events = Events::default();
        assert_eq!(events.push(&b":\n".repeat(LIMIT / 2), 1), Ok(None));
        assert_eq!(events.push(b"\n", 1), Err(Error::Protocol));
        let json = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        let mut body = format!("{json}{}", " ".repeat(LIMIT - json.len()));
        assert!(
            decode(fixture(200, "application/json", body.clone()), 1)
                .await
                .is_ok()
        );
        body.push(' ');
        assert_eq!(
            decode(fixture(200, "application/json", body), 1).await,
            Err(Error::Protocol)
        );
    }

    #[test]
    fn bad_version_header_values_and_large_calls_do_not_build() {
        let http = Http::new("https://example.invalid/mcp").unwrap();
        let mut req = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"read","_meta":{"io.modelcontextprotocol/protocolVersion":"wrong"}
        }});
        assert!(matches!(http.build(&req), Err(Error::Protocol)));
        req["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(VERSION);
        req["params"]["name"] = json!("bad\nname");
        assert!(matches!(http.build(&req), Err(Error::Protocol)));
        req["params"]["name"] = json!("read");
        req["params"]["arguments"] = json!({"x":"y".repeat(LIMIT)});
        assert!(matches!(http.build(&req), Err(Error::InvalidInput)));
    }
}

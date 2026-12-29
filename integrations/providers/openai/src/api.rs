//! Host-owned OpenAI wire API. It returns provider objects, never runtime actions.
//! A host using provider-hosted tools must separately authorize their effects.
use super::{OpenAi, Responses};
use reqwest::{Method, RequestBuilder, Response, header, multipart};
use serde_json::Value;
use toma_core::{Error, Result, parse_unique_json};

mod socket;
mod stream;
pub use socket::ResponseSocket;
pub use stream::Events;

const LIMIT: usize = 64 * 1024 * 1024;

/// A closed set of API paths. Dynamic IDs always occupy a single path segment.
#[derive(Clone, Copy)]
pub enum Operation<'a> {
    Respond,
    Response(&'a str),
    DeleteResponse(&'a str),
    Cancel(&'a str),
    InputItems(&'a str),
    CountTokens,
    Compact,
    Chat,
    Chats,
    Completion(&'a str),
    UpdateCompletion(&'a str),
    DeleteCompletion(&'a str),
    Messages(&'a str),
    NewConversation,
    Conversation(&'a str),
    UpdateConversation(&'a str),
    DeleteConversation(&'a str),
    AddItems(&'a str),
    Items(&'a str),
    Item(&'a str, &'a str),
    DeleteItem(&'a str, &'a str),
    Models,
    Model(&'a str),
    Files,
    File(&'a str),
    DeleteFile(&'a str),
    Embeddings,
    Moderations,
}

fn check_id(id: &str) -> Result<&str> {
    if id.is_empty()
        || id.len() > 512
        || matches!(id, "." | "..")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
    {
        Err(Error::InvalidInput)
    } else {
        Ok(id)
    }
}

impl<'a> Operation<'a> {
    fn route(self) -> Result<(Method, Vec<&'a str>)> {
        use Operation::*;
        let (get, post, delete) = (Method::GET, Method::POST, Method::DELETE);
        Ok(match self {
            Respond => (post, vec!["responses"]),
            Response(id) => (get, vec!["responses", check_id(id)?]),
            DeleteResponse(id) => (delete, vec!["responses", check_id(id)?]),
            Cancel(id) => (post, vec!["responses", check_id(id)?, "cancel"]),
            InputItems(id) => (get, vec!["responses", check_id(id)?, "input_items"]),
            CountTokens => (post, vec!["responses", "input_tokens"]),
            Compact => (post, vec!["responses", "compact"]),
            Chat => (post, vec!["chat", "completions"]),
            Chats => (get, vec!["chat", "completions"]),
            Completion(id) => (get, vec!["chat", "completions", check_id(id)?]),
            UpdateCompletion(id) => (post, vec!["chat", "completions", check_id(id)?]),
            DeleteCompletion(id) => (delete, vec!["chat", "completions", check_id(id)?]),
            Messages(id) => (get, vec!["chat", "completions", check_id(id)?, "messages"]),
            NewConversation => (post, vec!["conversations"]),
            Conversation(id) => (get, vec!["conversations", check_id(id)?]),
            UpdateConversation(id) => (post, vec!["conversations", check_id(id)?]),
            DeleteConversation(id) => (delete, vec!["conversations", check_id(id)?]),
            AddItems(id) => (post, vec!["conversations", check_id(id)?, "items"]),
            Items(id) => (get, vec!["conversations", check_id(id)?, "items"]),
            Item(id, item) => (
                get,
                vec!["conversations", check_id(id)?, "items", check_id(item)?],
            ),
            DeleteItem(id, item) => (
                delete,
                vec!["conversations", check_id(id)?, "items", check_id(item)?],
            ),
            Models => (get, vec!["models"]),
            Model(id) => (get, vec!["models", check_id(id)?]),
            Files => (get, vec!["files"]),
            File(id) => (get, vec!["files", check_id(id)?]),
            DeleteFile(id) => (delete, vec!["files", check_id(id)?]),
            Embeddings => (post, vec!["embeddings"]),
            Moderations => (post, vec!["moderations"]),
        })
    }
}

/// Explicit, trusted host API. Does not apply a Runtime's tool, schema or budget settings.
/// All request options are supplied by the host. Content and IDs may be sensitive.
pub struct Api<'a>(&'a OpenAi);
impl OpenAi {
    pub fn api(&self) -> Api<'_> {
        Api(self)
    }
}
impl Responses {
    pub fn api(&self) -> Api<'_> {
        self.transport.api()
    }
}

fn failure(e: reqwest::Error) -> Error {
    if e.is_timeout() {
        Error::Timeout
    } else {
        Error::Model
    }
}
async fn send(builder: RequestBuilder) -> Result<Response> {
    let response = builder.send().await.map_err(failure)?;
    if !response.status().is_success() {
        return Err(Error::Model);
    }
    Ok(response)
}
fn require_type(response: &Response, mime: &str) -> Result<()> {
    if response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .is_some_and(|s| s.trim().eq_ignore_ascii_case(mime))
    {
        Ok(())
    } else {
        Err(Error::Protocol)
    }
}
async fn read(mut response: Response) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(failure)? {
        if chunk.len() > LIMIT - data.len() {
            return Err(Error::StreamLimit);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}
async fn json(builder: RequestBuilder) -> Result<Value> {
    let response = send(builder).await?;
    if response.status() == reqwest::StatusCode::NO_CONTENT {
        return Ok(Value::Null);
    }
    require_type(&response, "application/json")?;
    let doc = parse_unique_json::<true>(&read(response).await?).map_err(|_| Error::Protocol)?;
    if !doc.is_object() {
        return Err(Error::Protocol);
    }
    Ok(doc)
}

impl Api<'_> {
    fn request(
        &self,
        op: Operation<'_>,
        mut body: Value,
        query: &[(&str, &str)],
        stream: bool,
    ) -> Result<RequestBuilder> {
        use Operation::*;
        let (method, route) = op.route()?;
        let mut request = self
            .0
            .endpoint
            .request(method.clone(), &route)?
            .bearer_auth(&self.0.key)
            .query(query);
        if query.iter().any(|(k, _)| k.eq_ignore_ascii_case("stream")) {
            return Err(Error::InvalidInput);
        }
        if method != Method::POST {
            if !body.is_null() {
                return Err(Error::InvalidInput);
            }
            if stream {
                if !matches!(op, Response(_)) {
                    return Err(Error::InvalidInput);
                }
                request = request.query(&[("stream", "true")]);
            }
            return Ok(request);
        }
        if matches!(op, Cancel(_)) && body.is_null() && !stream {
            return Ok(request);
        }
        let map = body.as_object_mut().ok_or(Error::InvalidInput)?;
        if matches!(op, Respond | Chat | Compact | CountTokens) {
            map.entry("model")
                .or_insert_with(|| self.0.model.clone().into());
        }
        if matches!(op, Respond | Chat) {
            if map.contains_key("previous_response_id") && map.contains_key("conversation") {
                return Err(Error::InvalidInput);
            }
            map.entry("store").or_insert(false.into());
            if map.get("stream").is_some_and(|v| v != stream) {
                return Err(Error::InvalidInput);
            }
            if stream {
                map.insert("stream".into(), true.into());
            }
        } else if stream {
            return Err(Error::InvalidInput);
        }
        Ok(request.json(&body))
    }
    /// Send full endpoint JSON, including hosted tools, output formats and API extensions.
    /// Pass Value::Null for bodyless calls. Retains usage, refusal and all output items.
    pub async fn call(
        &self,
        op: Operation<'_>,
        body: Value,
        query: &[(&str, &str)],
    ) -> Result<Value> {
        json(self.request(op, body, query, false)?).await
    }
    /// Stream a creation request, or resume a stored background response using starting_after.
    pub async fn stream(
        &self,
        op: Operation<'_>,
        body: Value,
        query: &[(&str, &str)],
    ) -> Result<Events> {
        let response = send(self.request(op, body, query, true)?).await?;
        require_type(&response, "text/event-stream")?;
        Ok(Events::new(response, matches!(op, Operation::Chat)))
    }
    /// Upload only bytes explicitly supplied by the host.
    pub async fn upload(&self, name: &str, purpose: &str, bytes: Vec<u8>) -> Result<Value> {
        if name.is_empty()
            || name.contains(['/', '\\', '"'])
            || name.chars().any(char::is_control)
            || bytes.is_empty()
            || bytes.len() > LIMIT
        {
            return Err(Error::InvalidInput);
        }
        let file = multipart::Part::bytes(bytes).file_name(name.to_owned());
        let form = multipart::Form::new()
            .text("purpose", check_id(purpose)?.to_owned())
            .part("file", file);
        json(
            self.0
                .endpoint
                .post(&["files"])?
                .bearer_auth(&self.0.key)
                .multipart(form),
        )
        .await
    }
    pub async fn file_content(&self, id: &str) -> Result<Vec<u8>> {
        read(
            send(
                self.0
                    .endpoint
                    .request(Method::GET, &["files", check_id(id)?, "content"])?
                    .bearer_auth(&self.0.key),
            )
            .await?,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resource_paths_preserve_gateway_and_validate_ids() -> Result<()> {
        use Operation::*;
        let p = OpenAi::new("m", "fixture")?.with_base_url("https://gateway.example/a/v1")?;
        for (op, method, path) in [
            (Respond, "POST", "responses"),
            (Response("r"), "GET", "responses/r"),
            (Cancel("r"), "POST", "responses/r/cancel"),
            (DeleteResponse("r"), "DELETE", "responses/r"),
            (InputItems("r"), "GET", "responses/r/input_items"),
            (CountTokens, "POST", "responses/input_tokens"),
            (Compact, "POST", "responses/compact"),
            (Chat, "POST", "chat/completions"),
            (Chats, "GET", "chat/completions"),
            (Completion("c"), "GET", "chat/completions/c"),
            (UpdateCompletion("c"), "POST", "chat/completions/c"),
            (DeleteCompletion("c"), "DELETE", "chat/completions/c"),
            (Messages("c"), "GET", "chat/completions/c/messages"),
            (Conversation("c"), "GET", "conversations/c"),
            (NewConversation, "POST", "conversations"),
            (UpdateConversation("c"), "POST", "conversations/c"),
            (DeleteConversation("c"), "DELETE", "conversations/c"),
            (AddItems("c"), "POST", "conversations/c/items"),
            (Items("c"), "GET", "conversations/c/items"),
            (Item("c", "i"), "GET", "conversations/c/items/i"),
            (DeleteItem("c", "i"), "DELETE", "conversations/c/items/i"),
            (Models, "GET", "models"),
            (Model("m"), "GET", "models/m"),
            (Files, "GET", "files"),
            (File("f"), "GET", "files/f"),
            (DeleteFile("f"), "DELETE", "files/f"),
            (Embeddings, "POST", "embeddings"),
            (Moderations, "POST", "moderations"),
        ] {
            let body = if method == "POST" {
                json!({})
            } else {
                Value::Null
            };
            let req = p.api().request(op, body, &[], false)?.build().unwrap();
            assert_eq!(req.method(), method);
            assert_eq!(
                req.url().as_str(),
                format!("https://gateway.example/a/v1/{path}")
            );
            assert_eq!(req.headers()["authorization"], "Bearer fixture");
        }
        for id in ["", "../path", "..", "f?q", "#", "f%2fother"] {
            assert!(
                p.api()
                    .request(Item("c", id), Value::Null, &[], false)
                    .is_err()
            );
        }
        Ok(())
    }
    #[test]
    fn raw_continuation_and_reserved_runtime_fields_are_separate() -> Result<()> {
        for field in [
            "model",
            "store",
            "tool_choice",
            "tools",
            "stream",
            "input",
            "instructions",
            "base_url",
            "max_output_tokens",
            "previous_response_id",
        ] {
            assert!(
                Responses::new("m", "k", 42)?
                    .option(field, json!("x"))
                    .is_err()
            );
        }
        let p = Responses::new("m", "k", 42)?;
        let req = p
            .api()
            .request(
                Operation::Response("r"),
                Value::Null,
                &[("starting_after", "3")],
                true,
            )?
            .build()
            .unwrap();
        assert_eq!(req.url().query(), Some("starting_after=3&stream=true"));
        Ok(())
    }
}

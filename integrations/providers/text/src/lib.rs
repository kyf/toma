//! Transport helpers for model providers. No API keys or URLs from model turns.
mod endpoint;
pub use endpoint::Endpoint;
use reqwest::{Client, Request, Response, header::HeaderValue};
use serde_json::Value;
use std::{num::NonZeroU32, time::Duration};
use toma_core::{Error, Reply, Result, Turn};
use toma_model::ModelRequest;

const LIMIT: usize = 4 * 1024 * 1024;

pub fn client(local: bool) -> Result<Client> {
    Client::builder()
        .https_only(!local)
        .resolve_to_addrs(
            "localhost",
            &[
                (std::net::Ipv4Addr::LOCALHOST, 0).into(),
                (std::net::Ipv6Addr::LOCALHOST, 0).into(),
            ],
        )
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|_| Error::Model)
}

pub fn validate(model: &str, max: u32) -> Result<NonZeroU32> {
    if !(1..=128).contains(&model.len())
        || !model.as_bytes()[0].is_ascii_alphanumeric()
        || !model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-:".contains(&b))
    {
        return Err(Error::Config("invalid model identifier".into()));
    }
    NonZeroU32::new(max).ok_or_else(|| Error::Config("missing completion limit".into()))
}

pub fn credential(token: &str, bearer: bool) -> Result<HeaderValue> {
    if !(1..=4096).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::Config("invalid model credential".into()));
    }
    let mut header = if bearer {
        HeaderValue::from_str(&format!("Bearer {token}"))
    } else {
        HeaderValue::from_str(token)
    }
    .map_err(|_| Error::Config("invalid model credential".into()))?;
    header.set_sensitive(true);
    Ok(header)
}

/// Avoid silently converting JSON or dropping prior calls and tool results.
pub fn messages(
    request: &ModelRequest<'_>,
    encode: impl Fn(bool, &str) -> Value,
) -> Result<Vec<Value>> {
    if !request.tools.is_empty() {
        return Err(Error::UnsupportedModel);
    }
    if request.history.len().is_multiple_of(2) {
        return Err(Error::Protocol);
    }
    request
        .history
        .iter()
        .enumerate()
        .map(|(index, turn)| {
            let user = index % 2 == 0;
            let text = match turn {
                Turn::User(text) if user => text,
                Turn::Assistant(Reply::Final(Value::String(text))) if !user => text,
                _ => return Err(Error::Protocol),
            };
            if text.trim().is_empty() {
                return Err(Error::Protocol);
            }
            Ok(encode(user, text))
        })
        .collect()
}

pub fn final_text(value: &Value) -> Result<Reply> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(|s| Reply::Final(s.into()))
        .ok_or(Error::Protocol)
}

pub fn single(value: &Value) -> Result<&Value> {
    match value.as_array().map(Vec::as_slice) {
        Some([one]) => Ok(one),
        _ => Err(Error::Protocol),
    }
}

fn transport_error(error: reqwest::Error) -> Error {
    if error.is_timeout() {
        Error::Timeout
    } else {
        Error::Model
    }
}

pub async fn send(client: &Client, request: Request) -> Result<Value> {
    let response = client.execute(request).await.map_err(transport_error)?;
    parse(response).await
}

async fn parse(mut response: Response) -> Result<Value> {
    if response.status() != reqwest::StatusCode::OK {
        return Err(Error::Model);
    }
    if response
        .content_length()
        .is_some_and(|length| length > LIMIT as u64)
    {
        return Err(Error::Protocol);
    }
    let mut bytes = vec![];
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if chunk.len() > LIMIT - bytes.len() {
            return Err(Error::Protocol);
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| Error::Protocol)?;
    if !value.is_object() || !value["error"].is_null() {
        return Err(Error::Protocol);
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn only_successful_bounded_json_without_service_errors_is_decoded() {
        let failure = json!({"error":"private"}).to_string();
        let success = json!({"ok":true});
        for (code, data, expected) in [
            (200, success.to_string(), Ok(success)),
            (302, "private".to_owned(), Err(Error::Model)),
            (429, "private".to_owned(), Err(Error::Model)),
            (200, failure, Err(Error::Protocol)),
            (200, "invalid".to_owned(), Err(Error::Protocol)),
            (200, " ".repeat(LIMIT + 1), Err(Error::Protocol)),
        ] {
            let response = http::Response::builder().status(code).body(data).unwrap();
            assert_eq!(parse(response.into()).await, expected);
        }
    }

    #[test]
    fn only_alternating_plain_text_history_is_supported() {
        let encode = |user, text: &str| json!([user, text]);
        let user = Turn::User("x".into());
        let number = Turn::Assistant(Reply::Final(json!(42)));
        let tool = Turn::ToolResult {
            call_id: "call".into(),
            output: json!("text"),
        };
        let two_users = vec![user.clone(), user.clone(), user.clone()];
        let non_text = vec![user.clone(), number, user.clone()];
        for turns in [vec![], two_users, non_text, vec![tool]] {
            let request = ModelRequest {
                instructions: "",
                history: &turns,
                tools: &[],
            };
            assert_eq!(messages(&request, encode), Err(Error::Protocol));
        }
        let tools = [toma_core::ToolSpec {
            name: "t".into(),
            description: "".into(),
            input_schema: json!({}),
        }];
        let request = ModelRequest {
            instructions: "",
            history: &[user],
            tools: &tools,
        };
        assert_eq!(messages(&request, encode), Err(Error::UnsupportedModel));
    }

    #[test]
    fn identifiers_and_headers_reject_ambiguous_input() {
        for model in ["", "../other", "a?token", "a/b", "-x"] {
            assert!(validate(model, 20).is_err());
        }
        assert!(validate("m", 0).is_err());
        for s in ["", "a\nb", "a b"] {
            assert!(credential(s, true).is_err());
        }
        assert!(credential("fixture", false).unwrap().is_sensitive());
    }
}

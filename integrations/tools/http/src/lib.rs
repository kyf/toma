//! One host-pinned HTTPS GET per lookup. The model supplies only a record ID.
use async_trait::async_trait;
use reqwest::{Method, Request, Response, StatusCode, Url, header};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::time::Duration;
use toma_core::{Error, Result, Scope, ToolSpec};
use toma_tool::DynTool;

const MAX_URL: usize = 4096;
const MAX_BODY: usize = 1024 * 1024;

/// Trusted binding. Preserve the requested URL and method, do not follow
/// redirects, and return the original status, headers and streaming body.
/// Scope is for local access checks. Never send the raw scope as credentials.
#[async_trait]
pub trait Transport: Send + Sync {
    async fn get(&self, scope: &Scope, request: Request) -> Result<Response>;
}

struct Https(reqwest::Client);

#[async_trait]
impl Transport for Https {
    async fn get(&self, _: &Scope, request: Request) -> Result<Response> {
        self.0.execute(request).await.map_err(http_error)
    }
}

fn http_error(error: reqwest::Error) -> Error {
    if error.is_timeout() {
        Error::Timeout
    } else {
        Error::Tool
    }
}

type Permit = dyn Fn(&Scope, &str) -> bool + Send + Sync;
type Project<T> = dyn Fn(&Scope, &str, T) -> Option<Value> + Send + Sync;

/// A read-only tool. Bind a trusted lookup endpoint, authorize each record,
/// then check the typed response and explicitly return only releasable fields.
pub struct HttpLookup<T> {
    spec: ToolSpec,
    endpoint: Url,
    transport: Box<dyn Transport>,
    permit: Box<Permit>,
    project: Box<Project<T>>,
    max_url: usize,
    max_body: usize,
}

impl<T: DeserializeOwned> HttpLookup<T> {
    /// Direct HTTPS without credentials, environment proxies, retries or redirects.
    pub fn new(
        name: &str,
        description: &str,
        endpoint: &str,
        permit: impl Fn(&Scope, &str) -> bool + Send + Sync + 'static,
        project: impl Fn(&Scope, &str, T) -> Option<Value> + Send + Sync + 'static,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| Error::Tool)?;
        Self::with_transport(name, description, endpoint, permit, project, Https(client))
    }

    /// Use a trusted host transport, e.g. for deterministic offline tests.
    pub fn with_transport(
        name: &str,
        description: &str,
        endpoint: &str,
        permit: impl Fn(&Scope, &str) -> bool + Send + Sync + 'static,
        project: impl Fn(&Scope, &str, T) -> Option<Value> + Send + Sync + 'static,
        transport: impl Transport + 'static,
    ) -> Result<Self> {
        if !(1..=64).contains(&name.len())
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || description.trim().is_empty()
            || description.len() > 1024
        {
            return Err(Error::Config("invalid lookup descriptor".into()));
        }
        let address = endpoint.strip_prefix("https://").ok_or(Error::Denied)?;
        if endpoint.len() > MAX_URL
            || endpoint
                .bytes()
                .any(|b| b.is_ascii_control() || matches!(b, b' ' | b'\\'))
            || address
                .split('/')
                .next()
                .is_none_or(|s| s.is_empty() || s.contains('@'))
        {
            return Err(Error::Denied);
        }
        let endpoint = Url::parse(endpoint).map_err(|_| Error::Denied)?;
        if endpoint.scheme() != "https"
            || endpoint.host().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(Error::Denied);
        }
        let input_schema = json!({
            "type":"object", "additionalProperties":false, "required":["id"],
            "properties":{"id":{"type":"string","pattern":"^[A-Za-z0-9_-]{1,128}$"}}
        });
        Ok(Self {
            spec: ToolSpec {
                name: name.into(),
                description: description.into(),
                input_schema,
            },
            endpoint,
            transport: Box::new(transport),
            permit: Box::new(permit),
            project: Box::new(project),
            max_url: MAX_URL,
            max_body: MAX_BODY,
        })
    }

    /// Byte ceilings for the fully encoded URL and both the raw and projected JSON.
    pub fn limits(mut self, url_bytes: usize, body_bytes: usize) -> Result<Self> {
        if !(1..=MAX_URL).contains(&url_bytes) || !(1..=MAX_BODY).contains(&body_bytes) {
            return Err(Error::Config("invalid lookup byte limits".into()));
        }
        self.max_url = url_bytes;
        self.max_body = body_bytes;
        Ok(self)
    }

    fn authorize(&self, scope: &Scope, id: &str) -> Result<()> {
        if [&scope.tenant, &scope.subject, &scope.session]
            .iter()
            .any(|s| s.trim().is_empty())
            || !(self.permit)(scope, id)
        {
            return Err(Error::Denied);
        }
        Ok(())
    }
}

#[async_trait]
impl<T: DeserializeOwned + Send> DynTool for HttpLookup<T> {
    fn spec(&self) -> Result<ToolSpec> {
        Ok(self.spec.clone())
    }

    async fn call(&self, scope: &Scope, args: Value) -> Result<Value> {
        let id = args
            .as_object()
            .filter(|o| o.len() == 1)
            .and_then(|o| o.get("id"))
            .and_then(Value::as_str)
            .filter(|s| {
                (1..=128).contains(&s.len())
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
            .ok_or(Error::InvalidInput)?;
        let mut url = self.endpoint.clone();
        url.query_pairs_mut().append_pair("id", id);
        if url.as_str().len() > self.max_url {
            return Err(Error::InvalidInput);
        }
        let mut request = Request::new(Method::GET, url.clone());
        request.headers_mut().insert(
            header::ACCEPT,
            header::HeaderValue::from_static("application/json"),
        );
        self.authorize(scope, id)?;
        let response = self
            .transport
            .get(scope, request)
            .await
            .map_err(|error| match error {
                Error::Timeout | Error::Denied | Error::Cancelled => error,
                _ => Error::Tool,
            })?;
        if response.url() != &url {
            return Err(Error::Protocol);
        }
        let record = decode(response, self.max_body).await?;
        self.authorize(scope, id)?;
        let result = (self.project)(scope, id, record).ok_or(Error::Denied)?;
        if serde_json::to_vec(&result)
            .map_err(|_| Error::InvalidOutput)?
            .len()
            > self.max_body
        {
            return Err(Error::InvalidOutput);
        }
        self.authorize(scope, id)?;
        Ok(result)
    }
}

async fn decode<T: DeserializeOwned>(mut response: Response, limit: usize) -> Result<T> {
    let headers = response.headers();
    if response.status() != StatusCode::OK
        || headers.get_all(header::CONTENT_TYPE).iter().count() != 1
        || headers.contains_key(header::CONTENT_ENCODING)
        || (headers.contains_key(header::TRANSFER_ENCODING)
            && headers.contains_key(header::CONTENT_LENGTH))
        || headers.get_all(header::CONTENT_LENGTH).iter().count() > 1
    {
        return Err(Error::Protocol);
    }
    let mut mime = headers[header::CONTENT_TYPE]
        .to_str()
        .map_err(|_| Error::Protocol)?
        .split(';');
    if !mime
        .next()
        .unwrap_or_default()
        .trim()
        .eq_ignore_ascii_case("application/json")
        || mime
            .next()
            .is_some_and(|v| !v.trim().eq_ignore_ascii_case("charset=utf-8"))
        || mime.next().is_some()
    {
        return Err(Error::Protocol);
    }
    let size = headers
        .get(header::CONTENT_LENGTH)
        .map(|raw| {
            let value = raw.to_str().map_err(|_| Error::Protocol)?;
            if !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Error::Protocol);
            }
            value.parse::<usize>().map_err(|_| Error::Protocol)
        })
        .transpose()?;
    if size.is_some_and(|n| n > limit) {
        return Err(Error::Protocol);
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(http_error)? {
        if chunk.len() > limit - data.len() {
            return Err(Error::Protocol);
        }
        data.extend_from_slice(&chunk);
    }
    if size.is_some_and(|n| n != data.len()) || !data.trim_ascii_start().starts_with(b"{") {
        return Err(Error::Protocol);
    }
    serde_json::from_slice(&data).map_err(|_| Error::InvalidOutput)
}

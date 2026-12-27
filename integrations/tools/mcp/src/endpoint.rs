//! Host-mounted, request-scoped Streamable HTTP for the existing tools subset.
use crate::{Client, Http, LIMIT, Server, Transport, VERSION, server, streamable};
use async_trait::async_trait;
use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode as Status, header};
use http_body::Body;
use http_body_util::{BodyExt, Full};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::{sync::Semaphore, time::Instant};
use toma_core::{Error, Result, Scope};

mod wire;
type Authenticate = dyn Fn(&str) -> Option<Scope> + Send + Sync;
type Reply = Response<Full<Bytes>>;

/// POST /mcp on one host-selected authority. The host enforces connection,
/// header and TLS limits. This machine-to-machine subset rejects all Origins.
pub struct HttpEndpoint {
    server: Arc<Server>,
    authority: String,
    authenticate: Box<Authenticate>,
    slots: Semaphore,
    timeout: Duration,
}

pub(crate) fn valid_token(token: &str) -> bool {
    let raw = token.trim_end_matches('=');
    !raw.is_empty()
        && token.len() <= 4096
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn check_headers(headers: &HeaderMap) -> std::result::Result<Option<usize>, Status> {
    if !single(headers, "content-type").is_some_and(|v| v.eq_ignore_ascii_case("application/json"))
        || headers.contains_key(header::CONTENT_ENCODING)
    {
        return Err(Status::UNSUPPORTED_MEDIA_TYPE);
    }
    let accept = single(headers, "accept").ok_or(Status::NOT_ACCEPTABLE)?;
    if !["application/json", "text/event-stream"]
        .iter()
        .all(|mime| {
            accept
                .split(',')
                .any(|v| v.trim().eq_ignore_ascii_case(mime))
        })
    {
        return Err(Status::NOT_ACCEPTABLE);
    }
    if single(headers, "mcp-protocol-version") != Some(VERSION)
        || !matches!(
            single(headers, "mcp-method"),
            Some("tools/list" | "tools/call")
        )
        || headers.contains_key(header::TRANSFER_ENCODING)
        || headers.contains_key(header::TRAILER)
    {
        return Err(Status::BAD_REQUEST);
    }
    if !headers.contains_key(header::CONTENT_LENGTH) {
        return Ok(None);
    }
    let n = single(headers, "content-length")
        .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or(Status::BAD_REQUEST)?;
    if n > LIMIT {
        return Err(Status::PAYLOAD_TOO_LARGE);
    }
    Ok(Some(n))
}

async fn read<B: Body<Data = Bytes>>(
    body: B,
    length: Option<usize>,
) -> std::result::Result<Value, Status> {
    let mut bytes = Vec::new();
    let mut body = std::pin::pin!(body);
    // Bound empty frames too, even for an always-ready host body.
    let mut count = 0;
    while let Some(frame) = body.frame().await {
        count += 1;
        let data = frame
            .map_err(|_| Status::BAD_REQUEST)?
            .into_data()
            .map_err(|_| Status::BAD_REQUEST)?;
        if count > 4096 || data.len() > LIMIT - bytes.len() {
            return Err(Status::PAYLOAD_TOO_LARGE);
        }
        bytes.extend_from_slice(&data);
    }
    if length.is_some_and(|n| n != bytes.len()) {
        return Err(Status::BAD_REQUEST);
    }
    wire::decode(&bytes).map_err(|_| Status::BAD_REQUEST)
}

fn matches_headers(headers: &HeaderMap, request: &Value) -> bool {
    let params = &request["params"];
    if params["_meta"][server::PROTOCOL] != VERSION
        || request["method"].as_str() != single(headers, "mcp-method")
    {
        return false;
    }
    match request["method"].as_str() {
        Some("tools/list") => !headers.contains_key("mcp-name"),
        Some("tools/call") => single(headers, "mcp-name").is_some_and(|name| {
            name.len() <= 61 && crate::valid_name(name) && params["name"] == name
        }),
        _ => false,
    }
}

impl HttpEndpoint {
    /// Supply a canonical HTTPS host (and optional non-default port), not a URL.
    /// Authentication is a live, nonblocking lookup. Never recycle tokens.
    pub fn new(
        authority: &str,
        server: Arc<Server>,
        capacity: usize,
        timeout: Duration,
        authenticate: impl Fn(&str) -> Option<Scope> + Send + Sync + 'static,
    ) -> Result<Self> {
        let endpoint = format!("https://{authority}/mcp");
        let url = reqwest::Url::parse(&endpoint).map_err(|_| Error::InvalidInput)?;
        if authority.is_empty()
            || authority.len() > 255
            || authority.contains(['@', ',', '/', '?', '#'])
            || url.as_str() != endpoint
            || url.port() == Some(0)
            || !(1..=1024).contains(&capacity)
            || timeout.is_zero()
            || timeout > Duration::from_secs(300)
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            server,
            authority: authority.into(),
            authenticate: Box::new(authenticate),
            slots: Semaphore::new(capacity),
            timeout,
        })
    }

    /// Route the existing HTTP client through this handler without a socket.
    /// The credential's original scope remains pinned across discovery and use.
    pub fn client(self: &Arc<Self>, namespace: &str, token: &str) -> Result<Arc<Client>> {
        let http = Http::new(&format!("https://{}/mcp", self.authority))?.with_token(token)?;
        let scope = (self.authenticate)(token)
            .filter(server::valid_scope)
            .ok_or(Error::Denied)?;
        let local = Local {
            endpoint: self.clone(),
            http,
            scope: scope.clone(),
        };
        Client::build(namespace, local, Some(scope))
    }

    /// Drop the returned future on transport cancellation. No automatic retries.
    pub async fn handle<B: Body<Data = Bytes>>(&self, request: Request<B>) -> Reply {
        self.respond(request, None).await
    }

    async fn respond<B: Body<Data = Bytes>>(
        &self,
        request: Request<B>,
        bound: Option<&Scope>,
    ) -> Reply {
        let deadline = Instant::now() + self.timeout;
        let outcome = match tokio::time::timeout_at(
            deadline,
            self.dispatch(request, bound, deadline),
        )
        .await
        {
            Ok(result) if Instant::now() < deadline => result,
            _ => Err(Status::REQUEST_TIMEOUT),
        };
        let mut response = Response::builder().header(header::CACHE_CONTROL, "no-store");
        match outcome {
            Ok(bytes) => response
                .header(header::CONTENT_TYPE, "application/json")
                .body(Full::new(bytes)),
            Err(status) => {
                if status == Status::UNAUTHORIZED {
                    response = response.header(header::WWW_AUTHENTICATE, "Bearer");
                } else if status == Status::METHOD_NOT_ALLOWED {
                    response = response.header(header::ALLOW, "POST");
                }
                response.status(status).body(Full::default())
            }
        }
        .expect("static response headers")
    }

    async fn dispatch<B: Body<Data = Bytes>>(
        &self,
        request: Request<B>,
        bound: Option<&Scope>,
        deadline: Instant,
    ) -> std::result::Result<Bytes, Status> {
        let (parts, body) = request.into_parts();
        let headers = &parts.headers;
        if parts.uri.path() != "/mcp" || parts.uri.query().is_some() {
            return Err(Status::NOT_FOUND);
        }
        if parts.method != Method::POST {
            return Err(Status::METHOD_NOT_ALLOWED);
        }
        if headers.contains_key(header::ORIGIN)
            || single(headers, "host") != Some(self.authority.as_str())
            || parts
                .uri
                .authority()
                .is_some_and(|a| a.as_str() != self.authority)
            || parts.uri.scheme_str().is_some_and(|s| s != "https")
        {
            return Err(Status::FORBIDDEN);
        }
        let _permit = self
            .slots
            .try_acquire()
            .map_err(|_| Status::TOO_MANY_REQUESTS)?;
        let token = single(headers, "authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .filter(|s| valid_token(s))
            .ok_or(Status::UNAUTHORIZED)?;
        let scope = (self.authenticate)(token)
            .filter(server::valid_scope)
            .filter(|s| bound.is_none_or(|expected| expected == s))
            .ok_or(Status::UNAUTHORIZED)?;
        let authorized =
            || (self.authenticate)(token).as_ref() == Some(&scope) && Instant::now() < deadline;
        let request = read(body, check_headers(headers)?).await?;
        if !matches_headers(headers, &request) {
            return Err(Status::BAD_REQUEST);
        }
        let value = self
            .server
            .handle_authorized(&scope, request, authorized)
            .await
            .map_err(|e| {
                if e == Error::Denied {
                    Status::UNAUTHORIZED
                } else {
                    Status::BAD_REQUEST
                }
            })?;
        let bytes = serde_json::to_vec(&value).map_err(|_| Status::INTERNAL_SERVER_ERROR)?;
        if bytes.len() > LIMIT {
            return Err(Status::INTERNAL_SERVER_ERROR);
        }
        if !authorized() {
            return Err(Status::UNAUTHORIZED);
        }
        Ok(bytes.into())
    }
}

struct Local {
    endpoint: Arc<HttpEndpoint>,
    http: Http,
    scope: Scope,
}

#[async_trait]
impl Transport for Local {
    async fn exchange(&self, request: Value) -> Result<Value> {
        let id = request["id"].as_u64().ok_or(Error::Protocol)?;
        let mut outgoing: Request<reqwest::Body> = self
            .http
            .build(&request)?
            .try_into()
            .map_err(|_| Error::Protocol)?;
        outgoing.headers_mut().insert(
            header::HOST,
            self.endpoint
                .authority
                .parse()
                .map_err(|_| Error::Protocol)?,
        );
        let reply = self.endpoint.respond(outgoing, Some(&self.scope)).await;
        let (parts, body) = reply.into_parts();
        let bytes = body.collect().await.expect("infallible body").to_bytes();
        streamable::decode(Response::from_parts(parts, bytes).into(), id).await
    }
}

//! Host-mounted HTTP endpoint. The host supplies identity, transport and a shared pool.
//! No listener, secret store, ambient credentials or default exports.
mod mailbox;
mod trace;
mod writes;
use bytes::Bytes;
use http::{Method, Request, Response, StatusCode, header};
use http_body::Body;
use http_body_util::{BodyExt, Full};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{self, Write},
    time::Duration,
};
use tokio::sync::Semaphore;
use toma::{Error, InstancePool, Result, Scope, TemplateId};
pub use trace::{HttpTrace, TraceRoute, TraceSeed, propagate_trace};

const MAX_BODY: usize = 64 * 1024;
const MAX_RESPONSE: usize = 1024 * 1024;

type Authenticate = dyn Fn(&str) -> Option<Scope> + Send + Sync;
type Authorize = dyn Fn(&Scope, &str, &TemplateId) -> bool + Send + Sync;
type HttpResult = std::result::Result<(Vec<u8>, Option<HttpTrace>), StatusCode>;

/// One versioned endpoint for temporary runs. Templates remain owned by the host.
/// The credential resolver must be repeatable and may return None on revocation.
pub struct Server<'a> {
    pool: &'a InstancePool<'a>,
    exports: HashMap<String, TemplateId>,
    mailboxes: HashMap<(Scope, String), mailbox::Export>,
    authenticate: Box<Authenticate>,
    authorize: Box<Authorize>,
    slots: Semaphore,
    tracer: Option<Box<trace::Tracer>>,
}

// Hold the same server permit through authorization, dispatch and delivery.
struct Admission<'a> {
    _slot: tokio::sync::SemaphorePermit<'a>,
    credential: String,
    scope: Scope,
    bytes: Vec<u8>,
    parent: Option<trace::Parent>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    agent: String,
    input: String,
}

#[derive(Serialize)]
struct Output<'a> {
    output: &'a serde_json::Value,
    steps: u32,
}

#[derive(Default)]
struct Buffer(Vec<u8>);

impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_RESPONSE - self.0.len() {
            return Err(io::Error::other("response limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn respond(result: HttpResult) -> Response<Full<Bytes>> {
    let (code, bytes, trace) = match result {
        Ok((data, trace)) => (StatusCode::OK, data, trace),
        Err(code) => (
            code,
            format!("{{\"error\":{}}}", code.as_u16()).into_bytes(),
            None,
        ),
    };
    let mut response = Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store");
    if let Some(trace) = trace {
        response = response.extension(trace);
    }
    if code == StatusCode::UNAUTHORIZED {
        response = response.header(header::WWW_AUTHENTICATE, "Bearer");
    }
    if code == StatusCode::METHOD_NOT_ALLOWED {
        response = response.header(header::ALLOW, "POST");
    }
    response
        .body(Full::new(bytes.into()))
        .expect("constant headers")
}

fn status(error: Error) -> StatusCode {
    match error {
        Error::Denied | Error::Unknown(_) => StatusCode::FORBIDDEN,
        Error::BudgetCapacity | Error::BudgetExceeded | Error::Full => {
            StatusCode::TOO_MANY_REQUESTS
        }
        Error::Timeout => StatusCode::GATEWAY_TIMEOUT,
        Error::InvalidInput | Error::ContextLimit => StatusCode::UNPROCESSABLE_ENTITY,
        Error::Unavailable | Error::Cancelled => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_GATEWAY,
    }
}

fn valid_alias(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}

fn single(headers: &http::HeaderMap, name: header::HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn bearer(headers: &http::HeaderMap) -> Option<&str> {
    let (scheme, token) = single(headers, header::AUTHORIZATION)?.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("Bearer")
        && (1..=4096).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b)))
    .then_some(token)
}

impl<'a> Server<'a> {
    pub fn new(
        pool: &'a InstancePool<'a>,
        max_in_flight: usize,
        authenticate: impl Fn(&str) -> Option<Scope> + Send + Sync + 'static,
        authorize: impl Fn(&Scope, &str, &TemplateId) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        if !(1..=4096).contains(&max_in_flight) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            pool,
            exports: HashMap::new(),
            mailboxes: HashMap::new(),
            authenticate: Box::new(authenticate),
            authorize: Box::new(authorize),
            slots: Semaphore::new(max_in_flight),
            tracer: None,
        })
    }

    /// Only aliases registered by the host are reachable over HTTP.
    pub fn export(mut self, alias: &str, template: TemplateId) -> Result<Self> {
        template.validate()?;
        if !valid_alias(alias) || self.exports.insert(alias.to_owned(), template).is_some() {
            return Err(Error::Config("invalid or duplicate export".into()));
        }
        Ok(self)
    }

    /// Mount on an authenticated transport that validates HTTP framing and
    /// enforces header limits. The request JSON cannot provide an identity.
    pub async fn handle<B>(&self, request: Request<B>) -> Response<Full<Bytes>>
    where
        B: Body<Data = Bytes>,
    {
        respond(trace::isolated(self.dispatch(request)).await)
    }

    async fn admit<B>(
        &self,
        request: Request<B>,
        path: &str,
    ) -> std::result::Result<Admission<'_>, StatusCode>
    where
        B: Body<Data = Bytes>,
    {
        if request.uri().path() != path || request.uri().query().is_some() {
            return Err(StatusCode::NOT_FOUND);
        }
        if request.method() != Method::POST {
            return Err(StatusCode::METHOD_NOT_ALLOWED);
        }
        let _slot = self
            .slots
            .try_acquire()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let (parts, body) = request.into_parts();
        let headers = &parts.headers;
        let credential = bearer(headers).ok_or(StatusCode::UNAUTHORIZED)?;
        let scope = (self.authenticate)(credential).ok_or(StatusCode::UNAUTHORIZED)?;
        if !single(headers, header::CONTENT_TYPE)
            .is_some_and(|s| s.eq_ignore_ascii_case("application/json"))
            || headers.contains_key(header::CONTENT_ENCODING)
        {
            return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let length = if headers.contains_key(header::CONTENT_LENGTH) {
            let declared =
                single(headers, header::CONTENT_LENGTH).ok_or(StatusCode::BAD_REQUEST)?;
            if headers.contains_key(header::TRANSFER_ENCODING)
                || !declared.bytes().all(|c| c.is_ascii_digit())
            {
                return Err(StatusCode::BAD_REQUEST);
            }
            let n = declared
                .parse::<usize>()
                .map_err(|_| StatusCode::BAD_REQUEST)?;
            if n > MAX_BODY {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            Some(n)
        } else {
            None
        };
        let bytes = tokio::time::timeout(Duration::from_secs(5), read_input(body))
            .await
            .map_err(|_| StatusCode::REQUEST_TIMEOUT)??;
        if length.is_some_and(|n| n != bytes.len()) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(Admission {
            _slot,
            credential: credential.to_owned(),
            parent: self.tracer.as_ref().and_then(|_| trace::parent(headers)),
            scope,
            bytes,
        })
    }

    fn allows(&self, credential: &str, scope: &Scope, alias: &str, template: &TemplateId) -> bool {
        (self.authenticate)(credential).as_ref() == Some(scope)
            && (self.authorize)(scope, alias, template)
    }

    async fn dispatch<B>(&self, request: Request<B>) -> HttpResult
    where
        B: Body<Data = Bytes>,
    {
        let Admission {
            _slot,
            credential,
            scope,
            bytes,
            parent,
        } = self.admit(request, "/v1/runs").await?;
        let Input { agent, input } =
            serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
        if input.trim().is_empty() || !valid_alias(&agent) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let template = self.exports.get(&agent).ok_or(StatusCode::FORBIDDEN)?;
        let check = || {
            if !self.allows(&credential, &scope, &agent, template) {
                Err(StatusCode::FORBIDDEN)
            } else {
                Ok(())
            }
        };
        check()?;
        let mut trace = self.begin_trace(&scope, TraceRoute::Run, parent);
        if self.tracer.is_some() {
            check()?;
        }
        let mut instance = self
            .pool
            .spawn(scope.clone(), &template.name, &template.version)
            .map_err(status)?;
        check()?;
        let report = trace::scoped(
            &scope,
            trace,
            instance.send_authorized(&input, || check().is_ok()),
        )
        .await;
        if let Some(span) = &mut trace {
            span.run_id = Some(report.id);
        }
        let value = report.output.map_err(status)?;
        let mut buffer = Buffer::default();
        serde_json::to_writer(
            &mut buffer,
            &Output {
                output: &value,
                steps: report.steps,
            },
        )
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
        instance.finish_use().map_err(status)?;
        check()?;
        Ok((buffer.0, trace))
    }
}

async fn read_input<B: Body<Data = Bytes>>(body: B) -> std::result::Result<Vec<u8>, StatusCode> {
    let mut stream = std::pin::pin!(body);
    let mut bytes = Vec::new();
    // Bound frame overhead independently of the byte limit.
    for _ in 0..=MAX_BODY {
        let Some(frame) = stream.frame().await else {
            return Ok(bytes);
        };
        let data = frame
            .map_err(|_| StatusCode::BAD_REQUEST)?
            .into_data()
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        if data.len() > MAX_BODY - bytes.len() {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        bytes.extend_from_slice(&data);
    }
    Err(StatusCode::PAYLOAD_TOO_LARGE)
}

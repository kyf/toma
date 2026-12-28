//! Unary gRPC bridge for a host-mounted Toma Server. No listener or credentials.
//! Pass the same Server used for HTTP to run(request, |req| server.handle(req)).
use bytes::{BufMut, Bytes, BytesMut};
use futures_util::stream;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, Version, header};
use http_body::{Body, Frame};
use http_body_util::{BodyExt, Full, StreamBody, combinators::UnsyncBoxBody};
use prost::Message;
use serde::{Deserialize, Serialize};
use std::{
    convert::Infallible,
    sync::{Arc, OnceLock},
    time::Duration,
};

use tokio::time::Instant;

pub const MAILBOX_PATH: &str = "/toma.v1.Mailbox/Request";
const MAX_MAILBOX_WAIT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
enum Rpc {
    Run,
    Mailbox,
}

pub const RUN_PATH: &str = "/toma.v1.Agent/Run";
const MAX_MESSAGE: usize = 64 * 1024;
const PREFIX: usize = 5;
const MAX_WIRE: usize = PREFIX + MAX_MESSAGE;
const INVALID_ARGUMENT: u16 = 3;
const DEADLINE_EXCEEDED: u16 = 4;
const PERMISSION_DENIED: u16 = 7;
const RESOURCE_EXHAUSTED: u16 = 8;
const UNIMPLEMENTED: u16 = 12;
const INTERNAL: u16 = 13;
const UNAVAILABLE: u16 = 14;
const UNAUTHENTICATED: u16 = 16;

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct RunRequest {
    #[prost(string, tag = "1")]
    pub agent: String,
    #[prost(string, tag = "2")]
    pub input: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct RunResponse {
    #[prost(bytes = "vec", tag = "1")]
    pub output_json: Vec<u8>,
    #[prost(uint32, tag = "2")]
    pub steps: u32,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct MailboxRequest {
    #[prost(string, tag = "1")]
    pub mailbox: String,
    #[prost(string, tag = "2")]
    pub body: String,
}

#[derive(Clone, PartialEq, Message, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxReply {
    #[prost(uint64, tag = "1")]
    pub request_id: u64,
    #[prost(uint64, tag = "2")]
    pub reply_id: u64,
    #[prost(string, tag = "3")]
    pub body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    output: serde_json::Value,
    steps: u32,
}

pub type RequestBody = UnsyncBoxBody<Bytes, u16>;
pub type ResponseBody = UnsyncBoxBody<Bytes, Infallible>;

fn single<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, u16> {
    let mut values = headers.get_all(name).iter();
    let first = values.next();
    if values.next().is_some() {
        return Err(INVALID_ARGUMENT);
    }
    first
        .map(|v| v.to_str().map_err(|_| INVALID_ARGUMENT))
        .transpose()
}

fn timeout(value: &str) -> Result<Duration, u16> {
    let Some((&unit, number)) = value.as_bytes().split_last() else {
        return Err(INVALID_ARGUMENT);
    };
    if !(1..=8).contains(&number.len()) || !number.iter().all(u8::is_ascii_digit) {
        return Err(INVALID_ARGUMENT);
    }
    let n = number
        .iter()
        .fold(0_u64, |sum, byte| sum * 10 + u64::from(*byte - b'0'));
    match unit {
        b'H' => Ok(Duration::from_secs(n * 3600)),
        b'M' => Ok(Duration::from_secs(n * 60)),
        b'S' => Ok(Duration::from_secs(n)),
        b'm' => Ok(Duration::from_millis(n)),
        b'u' => Ok(Duration::from_micros(n)),
        b'n' => Ok(Duration::from_nanos(n)),
        _ => Err(INVALID_ARGUMENT),
    }
}

fn metadata<B>(request: &Request<B>, path: &str) -> Result<(Option<Duration>, Option<usize>), u16> {
    if request.uri().path() != path || request.uri().query().is_some() {
        return Err(UNIMPLEMENTED);
    }
    let h = request.headers();
    if single(h, "te")? != Some("trailers")
        || h.contains_key(header::TRANSFER_ENCODING)
        || h.contains_key(header::CONTENT_ENCODING)
    {
        return Err(INVALID_ARGUMENT);
    }
    if !matches!(single(h, "grpc-encoding")?, None | Some("identity")) {
        return Err(UNIMPLEMENTED);
    }
    let length = single(h, "content-length")?
        .map(|value| {
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(INVALID_ARGUMENT);
            }
            let size = value.parse::<usize>().map_err(|_| INVALID_ARGUMENT)?;
            if size > MAX_WIRE {
                return Err(RESOURCE_EXHAUSTED);
            }
            Ok(size)
        })
        .transpose()?;
    let deadline = single(h, "grpc-timeout")?.map(timeout).transpose()?;
    Ok((deadline, length))
}

async fn decode<B: Body<Data = Bytes>>(
    body: B,
    length: Option<usize>,
    rpc: Rpc,
) -> Result<Bytes, u16> {
    let mut body = std::pin::pin!(body);
    let mut wire = Vec::new();
    let mut frames = 0;
    while let Some(frame) = body.frame().await {
        let bytes = frame
            .map_err(|_| INVALID_ARGUMENT)?
            .into_data()
            .map_err(|_| INVALID_ARGUMENT)?;
        frames += 1;
        if frames > MAX_WIRE || bytes.len() > MAX_WIRE - wire.len() {
            return Err(RESOURCE_EXHAUSTED);
        }
        wire.extend_from_slice(&bytes);
    }
    if length.is_some_and(|n| n != wire.len()) || wire.len() < PREFIX {
        return Err(INVALID_ARGUMENT);
    }
    match wire[0] {
        0 => {}
        1 => return Err(UNIMPLEMENTED),
        _ => return Err(INVALID_ARGUMENT),
    }
    let size =
        u32::from_be_bytes(wire[1..PREFIX].try_into().map_err(|_| INVALID_ARGUMENT)?) as usize;
    if size > MAX_MESSAGE {
        return Err(RESOURCE_EXHAUSTED);
    }
    if wire.len() != PREFIX + size {
        return Err(INVALID_ARGUMENT);
    }
    let payload = &wire[PREFIX..];
    // Both messages require two nonempty fields. Unknown or repeated fields
    // and nonminimal varints increase wire size over canonical re-encoding.
    let json = match rpc {
        Rpc::Run => {
            let message = RunRequest::decode(payload).map_err(|_| INVALID_ARGUMENT)?;
            if message.encoded_len() != size || message.agent.is_empty() || message.input.is_empty()
            {
                return Err(INVALID_ARGUMENT);
            }
            serde_json::to_vec(&message)
        }
        Rpc::Mailbox => {
            let message = MailboxRequest::decode(payload).map_err(|_| INVALID_ARGUMENT)?;
            if message.encoded_len() != size
                || message.mailbox.is_empty()
                || message.body.is_empty()
            {
                return Err(INVALID_ARGUMENT);
            }
            serde_json::to_vec(&message)
        }
    }
    .map_err(|_| INTERNAL)?;
    if json.len() > MAX_MESSAGE {
        return Err(RESOURCE_EXHAUSTED);
    }
    Ok(json.into())
}

fn reply(code: u16, data: Bytes) -> Response<ResponseBody> {
    let mut trailers = HeaderMap::new();
    trailers.insert("grpc-status", HeaderValue::from(code));
    let body = Full::new(data)
        .with_trailers(async move { Some(Ok(trailers)) })
        .boxed_unsync();
    Response::builder()
        .version(Version::HTTP_2)
        .header(header::CONTENT_TYPE, "application/grpc")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body)
        .expect("constant gRPC response")
}

fn failure(code: u16) -> Response<ResponseBody> {
    reply(code, Bytes::new())
}

fn translate(status: StatusCode) -> u16 {
    match status {
        StatusCode::UNAUTHORIZED => UNAUTHENTICATED,
        StatusCode::FORBIDDEN => PERMISSION_DENIED,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::PAYLOAD_TOO_LARGE => RESOURCE_EXHAUSTED,
        StatusCode::UNPROCESSABLE_ENTITY | StatusCode::BAD_REQUEST => INVALID_ARGUMENT,
        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => DEADLINE_EXCEEDED,
        StatusCode::SERVICE_UNAVAILABLE => UNAVAILABLE,
        _ => INTERNAL,
    }
}

async fn encode(response: Response<Full<Bytes>>, rpc: Rpc) -> Result<Response<ResponseBody>, u16> {
    if response.status() != StatusCode::OK {
        return Err(translate(response.status()));
    }
    let (parts, body) = response.into_parts();
    let data = body
        .collect()
        .await
        .expect("infallible full body")
        .to_bytes();
    if data.len() > 1024 * 1024 {
        return Err(RESOURCE_EXHAUSTED);
    }
    let wire = match rpc {
        Rpc::Run => {
            let output: Output = serde_json::from_slice(&data).map_err(|_| INTERNAL)?;
            frame(RunResponse {
                output_json: serde_json::to_vec(&output.output).map_err(|_| INTERNAL)?,
                steps: output.steps,
            })?
        }
        Rpc::Mailbox => {
            let message: MailboxReply = serde_json::from_slice(&data).map_err(|_| INTERNAL)?;
            if message.request_id == 0 || message.reply_id <= message.request_id {
                return Err(INTERNAL);
            }
            if message.body.len() > MAX_MESSAGE {
                return Err(RESOURCE_EXHAUSTED);
            }
            frame(message)?
        }
    };
    let mut result = reply(0, wire);
    *result.extensions_mut() = parts.extensions;
    Ok(result)
}

fn frame(response: impl Message) -> Result<Bytes, u16> {
    let mut wire = BytesMut::with_capacity(PREFIX + response.encoded_len());
    wire.put_u8(0);
    wire.put_u32(response.encoded_len() as u32);
    response.encode(&mut wire).map_err(|_| INTERNAL)?;
    Ok(wire.freeze())
}

/// Mount only on the authenticated host's HTTP/2 service. Use a shared
/// dispatch function that calls Server::handle so admission precedes body IO.
/// The host owns transport limits, TLS, stream reset and cancellation.
pub async fn run<B, F>(
    request: Request<B>,
    dispatch: impl FnOnce(Request<RequestBody>) -> F,
) -> Response<ResponseBody>
where
    B: Body<Data = Bytes> + Send + 'static,
    F: Future<Output = Response<Full<Bytes>>>,
{
    unary(request, Rpc::Run, |req, _| dispatch(req)).await
}

/// Mount only on MAILBOX_PATH. Forward the absolute deadline to
/// Server::handle_mailbox. Drop the future if the HTTP/2 stream is reset.
pub async fn mailbox<B, F>(
    request: Request<B>,
    dispatch: impl FnOnce(Request<RequestBody>, Instant) -> F,
) -> Response<ResponseBody>
where
    B: Body<Data = Bytes> + Send + 'static,
    F: Future<Output = Response<Full<Bytes>>>,
{
    unary(request, Rpc::Mailbox, |req, deadline| {
        dispatch(req, deadline.unwrap_or_else(Instant::now))
    })
    .await
}

async fn unary<B, F>(
    request: Request<B>,
    rpc: Rpc,
    dispatch: impl FnOnce(Request<RequestBody>, Option<Instant>) -> F,
) -> Response<ResponseBody>
where
    B: Body<Data = Bytes> + Send + 'static,
    F: Future<Output = Response<Full<Bytes>>>,
{
    let start = Instant::now();
    if request.method() != Method::POST
        || request.version() != Version::HTTP_2
        || !matches!(
            single(request.headers(), "content-type"),
            Ok(Some("application/grpc" | "application/grpc+proto"))
        )
    {
        let mut response = Response::new(Full::new(Bytes::new()).boxed_unsync());
        *response.status_mut() = StatusCode::UNSUPPORTED_MEDIA_TYPE;
        *response.version_mut() = request.version();
        return response;
    }
    let (path, endpoint) = match rpc {
        Rpc::Run => (RUN_PATH, "/v1/runs"),
        Rpc::Mailbox => (MAILBOX_PATH, "/v1/mailbox/request"),
    };
    let (limit, length) = match metadata(&request, path) {
        Ok(value) => value,
        Err(code) => return failure(code),
    };
    let limit = match rpc {
        Rpc::Run => limit,
        Rpc::Mailbox => Some(limit.unwrap_or(MAX_MAILBOX_WAIT).min(MAX_MAILBOX_WAIT)),
    };
    let deadline = match limit {
        Some(duration) => match start.checked_add(duration) {
            Some(at) if at > Instant::now() => Some(at),
            Some(_) => return failure(DEADLINE_EXCEEDED),
            None => return failure(INVALID_ARGUMENT),
        },
        None => None,
    };
    let (parts, body) = request.into_parts();
    // Poll the body only from inside the handler's credential and quota checks.
    // Remember the framing error because the JSON handler maps all body errors to 400.
    let rejected = Arc::new(OnceLock::new());
    let reason = rejected.clone();
    let input = StreamBody::new(stream::once(async move {
        decode(body, length, rpc)
            .await
            .map(Frame::data)
            .inspect_err(|code| {
                let _ = reason.set(*code);
            })
    }))
    .boxed_unsync();
    let mut req = Request::post(endpoint)
        .header(header::CONTENT_TYPE, "application/json")
        .body(input)
        .expect("constant adapter path");
    // Preserve repeated credentials so the original handler can reject ambiguity.
    for name in ["authorization", "traceparent"] {
        for value in parts.headers.get_all(name) {
            req.headers_mut().append(name, value.clone());
        }
    }
    let work = async move {
        let response = dispatch(req, deadline).await;
        if let Some(&code) = rejected.get() {
            return failure(code);
        }
        encode(response, rpc).await.unwrap_or_else(failure)
    };
    match deadline {
        Some(at) => match tokio::time::timeout_at(at, work).await {
            Ok(response) if Instant::now() < at => response,
            _ => failure(DEADLINE_EXCEEDED),
        },
        None => work.await,
    }
}

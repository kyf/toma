//! Optional HTTP traceparent version 00. The host owns identity, trust and ID generation.
use super::Server;
use http::{HeaderMap, HeaderValue, Request, Uri};
use std::num::{NonZeroU64, NonZeroU128};
use toma::{Error, Result, Scope};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceRoute {
    Run,
    ResumeWrite,
}

/// Supply fresh IDs for every operation, including a fallback root for malformed
/// input. By default, start a new trace even when the caller supplied a parent.
pub struct TraceSeed {
    root: NonZeroU128,
    span: NonZeroU64,
    sampled: bool,
    trust_parent: bool,
}

impl TraceSeed {
    pub fn new(root: u128, span: u64, sampled: bool) -> Result<Self> {
        Ok(Self {
            root: NonZeroU128::new(root).ok_or(Error::InvalidInput)?,
            span: NonZeroU64::new(span).ok_or(Error::InvalidInput)?,
            sampled,
            trust_parent: false,
        })
    }

    /// Use only on a trusted ingress that has authenticated the upstream.
    /// The sampling decision remains local.
    pub fn accept_trusted_parent(mut self) -> Self {
        self.trust_parent = true;
        self
    }
}

/// Local success metadata in http::Response extensions, never serialized by
/// the handler. Downstream services must authenticate independently.
#[derive(Clone, Copy)]
pub struct HttpTrace {
    pub trace_id: NonZeroU128,
    pub span_id: NonZeroU64,
    pub parent_span_id: Option<NonZeroU64>,
    pub sampled: bool,
    pub route: TraceRoute,
    /// Process-local Runtime ID. Standalone write recovery has no model run.
    pub run_id: Option<u64>,
}

pub(super) type Tracer = dyn Fn(&Scope, TraceRoute) -> Option<TraceSeed> + Send + Sync;
pub(super) struct Parent {
    trace: NonZeroU128,
    span: NonZeroU64,
}

// A strict subset of https://www.w3.org/TR/trace-context/ . Never store
// arbitrary metadata, accept an ambiguous header, or trust sampling flags.
pub(super) fn parent(headers: &HeaderMap) -> Option<Parent> {
    let mut values = headers.get_all("traceparent").iter();
    let raw = values.next()?.as_bytes();
    if values.next().is_some()
        || raw.len() != 55
        || &raw[..3] != b"00-"
        || raw[35] != b'-'
        || raw[52] != b'-'
    {
        return None;
    }
    let hex = |bytes: &[u8]| {
        bytes
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    };
    if !hex(&raw[3..35]) || !hex(&raw[36..52]) || !hex(&raw[53..]) {
        return None;
    }
    Some(Parent {
        trace: NonZeroU128::new(
            u128::from_str_radix(std::str::from_utf8(&raw[3..35]).ok()?, 16).ok()?,
        )?,
        span: NonZeroU64::new(
            u64::from_str_radix(std::str::from_utf8(&raw[36..52]).ok()?, 16).ok()?,
        )?,
    })
}

impl Server<'_> {
    /// Register a host trace policy. None disables propagation for this request.
    pub fn with_tracing(
        mut self,
        begin: impl Fn(&Scope, TraceRoute) -> Option<TraceSeed> + Send + Sync + 'static,
    ) -> Self {
        self.tracer = Some(Box::new(begin));
        self
    }

    pub(super) fn begin_trace(
        &self,
        scope: &Scope,
        route: TraceRoute,
        parent: Option<Parent>,
    ) -> Option<HttpTrace> {
        let seed = self.tracer.as_ref()?(scope, route)?;
        let parent = parent.filter(|p| seed.trust_parent && p.span != seed.span);
        Some(HttpTrace {
            trace_id: parent.as_ref().map_or(seed.root, |p| p.trace),
            span_id: seed.span,
            parent_span_id: parent.map(|p| p.span),
            sampled: seed.sampled,
            route,
            run_id: None,
        })
    }
}

tokio::task_local! {
    // Keep this per future, including nested calls on the same task. Detached
    // tasks never acquire the parent's context by default.
    static ACTIVE: Option<(Scope,HttpTrace)>;
}

pub(super) async fn isolated<T>(work: impl Future<Output = T>) -> T {
    ACTIVE.scope(None, work).await
}

pub(super) async fn scoped<T>(
    scope: &Scope,
    trace: Option<HttpTrace>,
    work: impl Future<Output = T>,
) -> T {
    ACTIVE
        .scope(trace.map(|trace| (scope.clone(), trace)), work)
        .await
}

/// Add one traceparent only to a fresh request for an explicitly authorized
/// destination. Returns false outside a traced call. Never copy other headers.
/// Build the destination and its own credentials independently of inbound data.
pub fn propagate_trace<B>(
    scope: &Scope,
    request: &mut Request<B>,
    permit: impl FnOnce(&Scope, &Uri) -> bool,
) -> Result<bool> {
    let headers = request.headers();
    if ["traceparent", "tracestate", "baggage"]
        .iter()
        .any(|name| headers.contains_key(*name))
    {
        return Err(Error::Conflict);
    }
    let current = ACTIVE
        .try_with(|active| match active {
            None => Ok(None),
            Some((owner, trace)) if owner == scope => Ok(Some(*trace)),
            Some(_) => Err(Error::Denied),
        })
        .unwrap_or(Ok(None))?;
    let Some(trace) = current else {
        return Ok(false);
    };
    if !permit(scope, request.uri()) {
        return Err(Error::Denied);
    }
    let encoded = format!(
        "00-{:032x}-{:016x}-{:02x}",
        trace.trace_id,
        trace.span_id,
        u8::from(trace.sampled)
    );
    let mut value = HeaderValue::from_str(&encoded).map_err(|_| Error::Protocol)?;
    value.set_sensitive(true);
    request.headers_mut().insert("traceparent", value);
    Ok(true)
}

//! Optional recovery route. Only the host can resolve an operation to a RunKey.
use super::{Admission, HttpResult, Server, TraceRoute, respond, status, trace, valid_alias};
use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body::Body;
use http_body_util::Full;
use serde::{Deserialize, Serialize};
use toma::{Error, RunKey, RunPhase, RunStore, Scope, WriteTool};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    agent: String,
    operation: String,
}

#[derive(Serialize)]
struct Output {
    phase: RunPhase,
}

impl Server<'_> {
    /// Explicitly mount POST /v1/writes/resume. Resolve an opaque operation
    /// against a trusted per-scope registry. Never derive a key from user input.
    /// A missing, revoked or rebound operation is denied. Approval is separate.
    pub async fn handle_write_resume<B: Body<Data = Bytes>, T: WriteTool>(
        &self,
        request: Request<B>,
        store: &dyn RunStore,
        tool: &T,
        resolve: impl Fn(&Scope, &str, &str) -> Option<RunKey>,
    ) -> Response<Full<Bytes>> {
        respond(trace::isolated(self.resume(request, store, tool, resolve)).await)
    }

    async fn resume<B: Body<Data = Bytes>, T: WriteTool>(
        &self,
        request: Request<B>,
        store: &dyn RunStore,
        tool: &T,
        resolve: impl Fn(&Scope, &str, &str) -> Option<RunKey>,
    ) -> HttpResult {
        let Admission {
            _slot,
            credential,
            scope,
            bytes,
            parent,
        } = self.admit(request, "/v1/writes/resume").await?;
        let Input { agent, operation } =
            serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
        if !valid_alias(&agent) || !valid_alias(&operation) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let template = self.exports.get(&agent).ok_or(StatusCode::FORBIDDEN)?;
        let access = || self.allows(&credential, &scope, &agent, template);
        if !access() {
            return Err(StatusCode::FORBIDDEN);
        }
        let key = resolve(&scope, &agent, &operation)
            .filter(|k| k.scope() == &scope)
            .ok_or(StatusCode::FORBIDDEN)?;
        let check = || access() && resolve(&scope, &agent, &operation).as_ref() == Some(&key);
        if !check() {
            return Err(StatusCode::FORBIDDEN);
        }
        let trace = self.begin_trace(&scope, TraceRoute::ResumeWrite, parent);
        if self.tracer.is_some() && !check() {
            return Err(StatusCode::FORBIDDEN);
        }
        let instance = self
            .pool
            .spawn(scope.clone(), &template.name, &template.version)
            .map_err(status)?;
        let phase = trace::scoped(
            &scope,
            trace,
            instance.resume_write_once(store, &key, tool, check),
        )
        .await
        .map_err(|err| match err {
            Error::Conflict | Error::InvalidTransition => StatusCode::CONFLICT,
            other => status(other),
        })?;
        if !check() {
            return Err(StatusCode::FORBIDDEN);
        }
        serde_json::to_vec(&Output { phase })
            .map(|data| (data, trace))
            .map_err(|_| StatusCode::BAD_GATEWAY)
    }
}

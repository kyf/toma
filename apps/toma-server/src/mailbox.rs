//! Explicit mailbox exports. The regular run endpoint cannot dispatch messages.
use super::{Admission, HttpResult, Server, respond, status, trace, valid_alias};
use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body::Body;
use http_body_util::Full;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout_at};
use toma::{Error, Result, Scope, communication::RequestChannel};

pub(super) struct Export {
    channel: RequestChannel,
    allows: Box<dyn Fn(&Scope) -> bool + Send + Sync>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    mailbox: String,
    body: String,
}

#[derive(Serialize)]
struct Output {
    request_id: u64,
    reply_id: u64,
    body: String,
}

impl Server<'_> {
    /// Pin an alias to a complete authenticated scope and two live endpoints.
    /// The grant is specific to this mailbox and independent of agent exports.
    pub fn export_mailbox(
        mut self,
        owner: Scope,
        alias: &str,
        channel: RequestChannel,
        allows: impl Fn(&Scope) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        toma::InstanceKey::validate_scope(&owner)?;
        if channel.tenant() != owner.tenant {
            return Err(Error::Denied);
        }
        if !valid_alias(alias) {
            return Err(Error::InvalidInput);
        }
        let entry = Export {
            channel,
            allows: Box::new(allows),
        };
        if self
            .mailboxes
            .insert((owner, alias.to_owned()), entry)
            .is_some()
        {
            return Err(Error::Config("duplicate mailbox export".into()));
        }
        Ok(self)
    }

    /// Opt-in adapter endpoint. Pass the absolute transport deadline so reading
    /// the body, queueing and waiting for the reply share the same budget.
    pub async fn handle_mailbox<B>(
        &self,
        request: Request<B>,
        deadline: Instant,
    ) -> Response<Full<Bytes>>
    where
        B: Body<Data = Bytes>,
    {
        if Instant::now() >= deadline {
            return respond(Err(StatusCode::GATEWAY_TIMEOUT));
        }
        let dispatch = trace::isolated(self.dispatch_mailbox(request, deadline));
        let result = timeout_at(deadline, dispatch).await;
        if Instant::now() >= deadline {
            return respond(Err(StatusCode::GATEWAY_TIMEOUT));
        }
        respond(result.unwrap_or(Err(StatusCode::GATEWAY_TIMEOUT)))
    }

    async fn dispatch_mailbox<B>(&self, request: Request<B>, deadline: Instant) -> HttpResult
    where
        B: Body<Data = Bytes>,
    {
        let Admission {
            _slot,
            credential,
            scope,
            bytes,
            ..
        } = self.admit(request, "/v1/mailbox/request").await?;
        let Input { mailbox, body } =
            serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
        if !valid_alias(&mailbox) || body.trim().is_empty() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let export = self
            .mailboxes
            .get(&(scope.clone(), mailbox))
            .ok_or(StatusCode::FORBIDDEN)?;
        let check = || {
            if (self.authenticate)(&credential).as_ref() != Some(&scope) || !(export.allows)(&scope)
            {
                return Err(StatusCode::FORBIDDEN);
            }
            Ok(())
        };
        check()?;
        let result = export.channel.request(body, deadline).await;
        check()?;
        let reply = result.map_err(status)?;
        let data = serde_json::to_vec(&Output {
            request_id: reply.request_id,
            reply_id: reply.reply_id,
            body: reply.body,
        })
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
        Ok((data, None))
    }
}

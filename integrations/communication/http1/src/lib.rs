//! One HTTP/1.1 exchange per connection. Identity and business policy remain in the handler.
use bytes::Bytes;
use futures_util::{StreamExt, stream::FuturesUnordered};
use http::{Request, Response, StatusCode, Version, header, uri::Authority};
use http_body_util::Full;
pub use hyper::body::Incoming;
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use std::{convert::Infallible, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpListener,
    sync::Semaphore,
    time::timeout,
};

/// Errors intentionally omit raw protocol data, addresses and credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    #[error("invalid HTTP endpoint")]
    Configuration,
    #[error("HTTP capacity exhausted")]
    Busy,
    #[error("HTTP deadline expired")]
    Timeout,
    #[error("HTTP connection failed")]
    Connection,
    #[error("HTTP listener failed")]
    Listener,
}

/// Connection outcomes, independent of application response status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransportStats {
    pub accepted: u64,
    pub failed: u64,
}

impl TransportStats {
    fn record(&mut self, result: Result<(), TransportError>) {
        if result.is_err() {
            self.failed += 1;
        }
    }
}

type Reply = Response<Full<Bytes>>;

pub struct Http1 {
    authority: Authority,
    limit: usize,
    slots: Semaphore,
    deadline: Duration,
}

impl Http1 {
    /// Match the complete Host including any explicit port. The deadline covers
    /// headers, request body, handler execution and response transmission together.
    pub fn new(host: &str, limit: usize, deadline: Duration) -> Result<Self, TransportError> {
        let authority: Authority = host.parse().map_err(|_| TransportError::Configuration)?;
        if host.contains(['@', ','])
            || authority.host().is_empty()
            || (authority.host().len() != host.len() && !matches!(authority.port_u16(), Some(1..)))
            || !(1..=4096).contains(&limit)
            || deadline.is_zero()
            || deadline > Duration::from_secs(300)
        {
            return Err(TransportError::Configuration);
        }
        Ok(Self {
            authority,
            limit,
            slots: Semaphore::new(limit),
            deadline,
        })
    }

    // Deliberately require fixed-length requests. Reject every transfer coding,
    // even if the parser has already normalized a conflicting Content-Length.
    fn accepts(&self, request: &Request<Incoming>) -> bool {
        let headers = request.headers();
        let mut hosts = headers.get_all(header::HOST).iter();
        request.version() == Version::HTTP_11
            && request.uri().scheme().is_none()
            && request.uri().authority().is_none()
            && request.uri().path().starts_with('/')
            && hosts.next().is_some_and(|h| {
                h.as_bytes()
                    .eq_ignore_ascii_case(self.authority.as_str().as_bytes())
            })
            && hosts.next().is_none()
            && headers.contains_key(header::CONTENT_LENGTH)
            && ![
                header::TRANSFER_ENCODING,
                header::TRAILER,
                header::UPGRADE,
                header::EXPECT,
            ]
            .iter()
            .any(|name| headers.contains_key(name))
    }

    /// Serve an already accepted stream. The host supplies transport protection.
    /// A connection error or timeout cannot prove that a write did not execute.
    pub async fn serve_one<I, F, R>(&self, io: I, dispatch: F) -> Result<(), TransportError>
    where
        I: AsyncRead + AsyncWrite + Unpin,
        F: Fn(Request<Incoming>) -> R,
        R: Future<Output = Reply>,
    {
        let _permit = self.slots.try_acquire().map_err(|_| TransportError::Busy)?;
        let service = service_fn(|request| {
            let handler = &dispatch;
            async move {
                let response = if self.accepts(&request) {
                    handler(request).await
                } else {
                    Response::builder()
                        .status(StatusCode::BAD_REQUEST)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::CACHE_CONTROL, "no-store")
                        .body(Full::new(Bytes::from_static(br#"{"error":400}"#)))
                        .expect("constant HTTP response")
                };
                Ok::<_, Infallible>(response)
            }
        });
        let connection = http1::Builder::new()
            .keep_alive(false)
            .header_read_timeout(None)
            .max_headers(64)
            .max_header_size(16 * 1024)
            .max_buf_size(32 * 1024)
            .serve_connection(TokioIo::new(io), service);
        timeout(self.deadline, connection)
            .await
            .map_err(|_| TransportError::Timeout)?
            .map_err(|_| TransportError::Connection)
    }

    /// Drive a host-bound local listener without detached tasks. Stop accepting on
    /// shutdown and drain admitted connections under their original deadlines.
    pub async fn serve_loopback<F, R>(
        &self,
        listener: TcpListener,
        stop: impl Future<Output = ()>,
        dispatch: F,
    ) -> Result<TransportStats, TransportError>
    where
        F: Fn(Request<Incoming>) -> R,
        R: Future<Output = Reply>,
    {
        if !listener
            .local_addr()
            .map_err(|_| TransportError::Listener)?
            .ip()
            .is_loopback()
        {
            return Err(TransportError::Configuration);
        }
        tokio::pin!(stop);
        let mut active = FuturesUnordered::new();
        let mut stats = TransportStats::default();
        let result = loop {
            tokio::select! {
                biased;
                _ = &mut stop => break Ok(()),
                Some(done) = active.next(), if !active.is_empty() => {
                    stats.record(done);
                }
                next = listener.accept(), if active.len() < self.limit => {
                    let Ok((io, _)) = next else {
                        break Err(TransportError::Listener);
                    };
                    stats.accepted += 1;
                    active.push(self.serve_one(io, &dispatch));
                }
            }
        };
        drop(listener);
        while let Some(done) = active.next().await {
            stats.record(done);
        }
        result.map(|()| stats)
    }
}

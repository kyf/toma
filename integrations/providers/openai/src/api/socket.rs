//! One host-owned Responses socket. Multiplexed stream_id values stay on the wire.
use super::*;
use futures_util::{SinkExt, StreamExt};
use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};
use tokio::{net::TcpStream, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, client_async_tls,
    tungstenite::{Message, client::IntoClientRequest},
};

const WAIT: Duration = Duration::from_secs(60);

pub struct ResponseSocket {
    inner: WebSocketStream<MaybeTlsStream<TcpStream>>,
    model: String,
}

impl Api<'_> {
    /// Direct handshake, without proxies, automatic redirects or reconnection.
    pub async fn socket(&self) -> Result<ResponseSocket> {
        let mut url = self
            .0
            .endpoint
            .post(&["responses"])?
            .build()
            .map_err(|_| Error::Model)?
            .url()
            .clone();
        url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
            .map_err(|_| Error::InvalidInput)?;
        let port = url.port_or_known_default().ok_or(Error::InvalidInput)?;
        let host = url.host_str().ok_or(Error::InvalidInput)?;
        let mut req = url
            .as_str()
            .into_client_request()
            .map_err(|_| Error::InvalidInput)?;
        req.headers_mut().insert(
            header::AUTHORIZATION,
            toma_text_transport::credential(&self.0.key, true)?,
        );
        let connect = async {
            let tcp = if host == "localhost" {
                let addresses: [SocketAddr; 2] = [
                    (Ipv4Addr::LOCALHOST, port).into(),
                    (Ipv6Addr::LOCALHOST, port).into(),
                ];
                TcpStream::connect(&addresses[..]).await
            } else {
                TcpStream::connect((host.trim_matches(['[', ']']), port)).await
            }
            .map_err(|_| Error::Model)?;
            let (inner, _) = client_async_tls(req, tcp).await.map_err(|_| Error::Model)?;
            Ok(ResponseSocket {
                inner,
                model: self.0.model.clone(),
            })
        };
        timeout(WAIT, connect).await.map_err(|_| Error::Timeout)?
    }
}

impl ResponseSocket {
    /// Use explicit stream_id and previous_response_id for concurrent lanes or forks.
    pub async fn create(&mut self, mut body: Value) -> Result<()> {
        let obj = body.as_object_mut().ok_or(Error::InvalidInput)?;
        if obj.contains_key("stream")
            || obj.contains_key("background")
            || (obj.contains_key("conversation") && obj.contains_key("previous_response_id"))
        {
            return Err(Error::InvalidInput);
        }
        obj.insert("type".into(), "response.create".into());
        obj.entry("model").or_insert(self.model.clone().into());
        obj.entry("store").or_insert(false.into());
        self.send_event(&body).await
    }
    /// Additional provider events (e.g. steering) belong to the trusted host.
    pub async fn send_event(&mut self, event: &Value) -> Result<()> {
        if !event["type"].is_string() {
            return Err(Error::InvalidInput);
        }
        let msg = event.to_string();
        if msg.len() > LIMIT {
            return Err(Error::StreamLimit);
        }
        timeout(WAIT, self.inner.send(Message::text(msg)))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Model)
    }
    /// Use event type and response/stream IDs to correlate terminal results.
    pub async fn next_event(&mut self) -> Result<Value> {
        timeout(WAIT, async {
            loop {
                match self
                    .inner
                    .next()
                    .await
                    .ok_or(Error::Protocol)?
                    .map_err(|_| Error::Model)?
                {
                    Message::Text(data) => {
                        let doc = parse_unique_json::<true>(data.as_bytes())
                            .map_err(|_| Error::Protocol)?;
                        if !doc["type"].is_string() {
                            return Err(Error::Protocol);
                        }
                        return Ok(doc);
                    }
                    Message::Ping(_) | Message::Pong(_) => (),
                    _ => return Err(Error::Protocol),
                }
            }
        })
        .await
        .map_err(|_| Error::Timeout)?
    }
    pub async fn close(mut self) -> Result<()> {
        timeout(WAIT, self.inner.close(None))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Model)
    }
}

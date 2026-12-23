//! A bounded, single-flight MCP transport over pipes owned by this adapter.
//! The host starts and supervises the isolated server. No command strings are accepted.
use crate::{LIMIT, Transport};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot},
    time::{Instant, timeout, timeout_at},
};
use toma_core::{Error, Result};

struct Pending {
    id: u64,
    line: Vec<u8>,
    deadline: Instant,
    reply: oneshot::Sender<Result<Value>>,
}

pub struct Stdio {
    requests: mpsc::Sender<Pending>,
    budget: Duration,
}

impl Stdio {
    /// Call inside a Tokio runtime. The host retains the process handle for cleanup.
    pub fn new(
        stdin: impl AsyncWrite + Unpin + Send + 'static,
        stdout: impl AsyncRead + Unpin + Send + 'static,
        budget: Duration,
    ) -> Result<Self> {
        if budget.is_zero() || budget > Duration::from_secs(86400) {
            return Err(Error::Config("invalid MCP deadline".into()));
        }
        let handle = tokio::runtime::Handle::try_current().map_err(|_| Error::Unavailable)?;
        let (requests, rx) = mpsc::channel(1);
        handle.spawn(serve(stdin, BufReader::new(stdout), rx));
        Ok(Self { requests, budget })
    }
}

#[async_trait]
impl Transport for Stdio {
    async fn exchange(&self, request: Value) -> Result<Value> {
        let deadline = Instant::now() + self.budget;
        let id = request["id"].as_u64().ok_or(Error::Protocol)?;
        let mut line = serde_json::to_vec(&request).map_err(|_| Error::Protocol)?;
        if line.len() >= LIMIT {
            return Err(Error::InvalidInput);
        }
        line.push(b'\n');
        let (reply, rx) = oneshot::channel();
        timeout_at(
            deadline,
            self.requests.send(Pending {
                id,
                line,
                deadline,
                reply,
            }),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|_| Error::Unavailable)?;
        timeout_at(deadline, rx)
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Unavailable)?
    }
}

async fn write_frame(stdin: &mut (impl AsyncWrite + Unpin), line: &[u8]) -> Result<()> {
    stdin
        .write_all(line)
        .await
        .map_err(|_| Error::Unavailable)?;
    stdin.flush().await.map_err(|_| Error::Unavailable)
}

async fn read_frame(stdout: &mut BufReader<impl AsyncRead + Unpin>, id: u64) -> Result<Value> {
    let mut remaining = LIMIT;
    let mut line = Vec::new();
    while remaining > 0 {
        line.clear();
        let bytes = (&mut *stdout)
            .take(remaining as u64)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| Error::Unavailable)?;
        if bytes == 0 {
            return Err(Error::Unavailable);
        }
        if line.last() != Some(&b'\n') {
            return Err(Error::Protocol);
        }
        remaining -= bytes;
        let response: Value = serde_json::from_slice(&line).map_err(|_| Error::Protocol)?;
        if response.get("method").is_some() {
            crate::discard_notification(&response)?;
            continue;
        }
        crate::validate_response(&response, id)?;
        return Ok(response);
    }
    Err(Error::Protocol)
}

async fn cancel(stdin: &mut (impl AsyncWrite + Unpin), id: u64) {
    let mut line =
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id}})
            .to_string();
    line.push('\n');
    let _ = timeout(
        Duration::from_millis(100),
        write_frame(stdin, line.as_bytes()),
    )
    .await;
}

async fn serve(
    mut stdin: impl AsyncWrite + Unpin,
    mut stdout: BufReader<impl AsyncRead + Unpin>,
    mut rx: mpsc::Receiver<Pending>,
) {
    while let Some(Pending {
        id,
        line,
        deadline,
        mut reply,
    }) = rx.recv().await
    {
        if reply.is_closed() {
            continue;
        }
        if Instant::now() >= deadline {
            let _ = reply.send(Err(Error::Timeout));
            continue;
        }
        let sent = tokio::select! {
            biased;
            _=reply.closed()=>return,
            result=timeout_at(deadline,write_frame(&mut stdin,&line))=>result.unwrap_or(Err(Error::Timeout)),
        };
        if let Err(err) = sent {
            // An incomplete frame cannot safely be followed by any other frame.
            let _ = reply.send(Err(err));
            return;
        }
        let result = tokio::select! {
            biased;
            _=reply.closed()=>Err(Error::Cancelled),
            result=timeout_at(deadline,read_frame(&mut stdout,id))=>result.unwrap_or(Err(Error::Timeout)),
        };
        if matches!(result, Err(Error::Cancelled | Error::Timeout)) {
            let _ = reply.send(result);
            cancel(&mut stdin, id).await;
            return;
        }
        let failed = result.is_err();
        let _ = reply.send(result);
        if failed {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Client;
    use tokio::io::{self, DuplexStream};
    use toma_core::Scope;
    use toma_tool::DynTool;

    fn connect(ms: u64) -> (Stdio, BufReader<DuplexStream>) {
        let (client, server) = io::duplex(4096);
        let (stdout, stdin) = io::split(client);
        (
            Stdio::new(stdin, stdout, Duration::from_millis(ms)).unwrap(),
            BufReader::new(server),
        )
    }
    async fn read(server: &mut BufReader<DuplexStream>) -> Value {
        let mut msg = String::new();
        timeout(Duration::from_secs(3), server.read_line(&mut msg))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&msg).unwrap()
    }
    async fn send(server: &mut BufReader<DuplexStream>, response: Value) {
        let frame = format!("{response}\n");
        for part in frame.as_bytes().chunks(3) {
            server.get_mut().write_all(part).await.unwrap();
            tokio::task::yield_now().await;
        }
    }
    async fn check_eof(server: &mut BufReader<DuplexStream>) {
        let mut msg = String::new();
        assert_eq!(
            timeout(Duration::from_secs(2), server.read_line(&mut msg))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    }
    #[tokio::test]
    async fn discovery_call_and_clean_shutdown() {
        let (transport, mut server) = connect(3000);
        let endpoint = Client::new("demo", transport).unwrap();
        let peer = async {
            let list = read(&mut server).await;
            assert_eq!(list["method"], "tools/list");
            send(&mut server,json!({"jsonrpc":"2.0","id":list["id"],"result":{"resultType":"complete","tools":[{"name":"echo","inputSchema":{"type":"object"}}]}})).await;
            let request = read(&mut server).await;
            assert_eq!(request["method"], "tools/call");
            assert_eq!(request["params"]["arguments"]["key"], "line\n二");
            send(&mut server,json!({"jsonrpc":"2.0","id":request["id"],"result":{"resultType":"complete","content":[{"type":"text","text":"完成"}]}})).await;
            check_eof(&mut server).await;
        };
        let run = async move {
            let tool = endpoint.discover().await.unwrap().pop().unwrap();
            tool.call(
                &Scope::new("demo", "user", "s").unwrap(),
                json!({"key":"line\n二"}),
            )
            .await
        };
        let (result, ()) = tokio::join!(run, peer);
        assert_eq!(result.unwrap()["content"][0]["text"], "完成");
    }

    #[tokio::test]
    async fn bad_id_or_truncation_invalidates_connection() {
        for frame in [
            "{\"jsonrpc\":\"2.0\",\"id\":2}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":1}",
            "{malformed}\n",
        ] {
            let (transport, mut server) = connect(2000);
            let peer = async {
                read(&mut server).await;
                server.get_mut().write_all(frame.as_bytes()).await.unwrap();
                server.get_mut().shutdown().await.unwrap();
                check_eof(&mut server).await;
            };
            let (result, ()) = tokio::join!(transport.exchange(json!({"id":1})), peer);
            assert_eq!(result, Err(Error::Protocol));
            assert_eq!(
                transport.exchange(json!({"id":2})).await,
                Err(Error::Unavailable)
            );
        }
    }
    #[tokio::test]
    async fn deadline_sends_cancel_and_retires_channel() {
        let (transport, mut server) = connect(100);
        let peer = async {
            let call = read(&mut server).await;
            let cancellation = read(&mut server).await;
            assert_eq!(cancellation["method"], "notifications/cancelled");
            assert_eq!(cancellation["params"]["requestId"], call["id"]);
            check_eof(&mut server).await;
        };
        let (result, ()) = tokio::join!(transport.exchange(json!({"id":77})), peer);
        assert_eq!(result, Err(Error::Timeout));
    }
    #[tokio::test]
    async fn dropping_inflight_future_signals_cancel_without_retrying() {
        let (transport, mut server) = connect(5000);
        let mut run = Box::pin(transport.exchange(json!({"id":22})));
        tokio::select! {
            _=read(&mut server)=>{},
            _=&mut run=>panic!("request completed before any response")
        }
        drop(run);
        let frame = read(&mut server).await;
        assert_eq!(frame["params"]["requestId"], 22);
        check_eof(&mut server).await;
    }
    #[tokio::test]
    async fn ignores_logs_and_progress_but_rejects_server_requests() {
        let (transport, mut server) = connect(3000);
        let peer = async {
            read(&mut server).await;
            for method in ["notifications/progress", "notifications/message"] {
                send(
                    &mut server,
                    json!({"jsonrpc":"2.0","method":method,"params":{"private":"internal"}}),
                )
                .await;
            }
            send(
                &mut server,
                json!({"jsonrpc":"2.0","id":1,"result":{"resultType":"complete"}}),
            )
            .await;
            read(&mut server).await;
            send(
                &mut server,
                json!({"jsonrpc":"2.0","id":2,"method":"sampling/createMessage","params":{}}),
            )
            .await;
            check_eof(&mut server).await;
        };
        let request = async {
            let msg = transport.exchange(json!({"id":1})).await.unwrap();
            assert_eq!(msg["result"]["resultType"], "complete");
            assert!(!msg.to_string().contains("internal"));
            assert_eq!(
                transport.exchange(json!({"id":2})).await,
                Err(Error::Protocol)
            );
        };
        tokio::join!(request, peer);
    }
    #[tokio::test]
    async fn oversized_reply_is_bounded() {
        let (transport, mut server) = connect(3000);
        let peer = async {
            read(&mut server).await;
            server
                .get_mut()
                .write_all(&vec![b'x'; LIMIT])
                .await
                .unwrap();
            check_eof(&mut server).await;
        };
        let (result, ()) = tokio::join!(transport.exchange(json!({"id":1})), peer);
        assert_eq!(result, Err(Error::Protocol));
    }
}

//! One trusted host mailbox per authenticated Unix stream. No dynamic binding.
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::HashMap,
    fmt,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    time::{Instant, timeout},
};
use toma_communication::{Mailbox, Message};
use toma_core::{Error, Result};

// Six bytes per JSON-escaped control character, plus bounded headers.
const BODY: usize = 65_536;
const MAX_FRAME: usize = BODY * 6 + 8192;
const MAX_PENDING: usize = 32;
const MAX_WAIT: u64 = 60_000;
const MAX_TTL: u64 = 86_400_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnixAccess {
    Send,
    Receive,
    Reply,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame<T> {
    version: u8,
    packet: T,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
enum Command {
    Send {
        to: String,
        body: String,
        expires_ms: u64,
    },
    Receive {
        wait_ms: u64,
    },
    Reply {
        id: u64,
        body: String,
    },
    Discard {
        id: u64,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Delivery {
    id: u64,
    tenant: String,
    from: String,
    to: String,
    correlation_id: Option<u64>,
    expires_ms: Option<u64>,
    body: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Response {
    Sent(u64),
    Received(Delivery),
    Discarded,
    Denied,
    Invalid,
    Full,
    Conflict,
    Unavailable,
    Timeout,
}

fn valid_label(label: &str) -> bool {
    !label.trim().is_empty() && label.len() <= 256 && !label.chars().any(char::is_control)
}

fn now_ms() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Timeout)?
        .as_millis()
        .try_into()
        .map_err(|_| Error::Timeout)
}

fn duration_ms(value: Duration, max: u64) -> Result<u64> {
    if value < Duration::from_millis(1) || value > Duration::from_millis(max) {
        return Err(Error::InvalidInput);
    }
    Ok(value.as_millis() as u64)
}

async fn write<T: Serialize>(stream: &mut UnixStream, packet: T) -> Result<()> {
    let frame = serde_json::to_vec(&Frame { version: 1, packet }).map_err(|_| Error::Protocol)?;
    if frame.len() > MAX_FRAME {
        return Err(Error::InvalidInput);
    }
    stream
        .write_u32(frame.len() as u32)
        .await
        .map_err(|_| Error::Unavailable)?;
    stream
        .write_all(&frame)
        .await
        .map_err(|_| Error::Unavailable)
}

async fn read<T: DeserializeOwned>(stream: &mut UnixStream) -> Result<Option<T>> {
    let mut bytes = [0; 4];
    if stream
        .read(&mut bytes[..1])
        .await
        .map_err(|_| Error::Unavailable)?
        == 0
    {
        return Ok(None);
    }
    stream
        .read_exact(&mut bytes[1..])
        .await
        .map_err(|_| Error::Protocol)?;
    let n = u32::from_be_bytes(bytes) as usize;
    if !(1..=MAX_FRAME).contains(&n) {
        return Err(Error::Protocol);
    }
    let mut frame = vec![0; n];
    stream
        .read_exact(&mut frame)
        .await
        .map_err(|_| Error::Protocol)?;
    let Frame { version, packet } = serde_json::from_slice(&frame).map_err(|_| Error::Protocol)?;
    if version != 1 {
        return Err(Error::Protocol);
    }
    Ok(Some(packet))
}

/// Immutable message paired with this exact connection. Headers and content
/// cannot be substituted when requesting a reply.
pub struct UnixMessage {
    delivery: Delivery,
    owner: Arc<()>,
    settled: bool,
}

impl fmt::Debug for UnixMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnixMessage")
            .field("id", &self.id())
            .field("correlation_id", &self.correlation_id())
            .field("bytes", &self.body().len())
            .finish_non_exhaustive()
    }
}

impl UnixMessage {
    pub fn id(&self) -> u64 {
        self.delivery.id
    }
    pub fn tenant(&self) -> &str {
        &self.delivery.tenant
    }
    pub fn from(&self) -> &str {
        &self.delivery.from
    }
    pub fn to(&self) -> &str {
        &self.delivery.to
    }
    pub fn correlation_id(&self) -> Option<u64> {
        self.delivery.correlation_id
    }
    pub fn body(&self) -> &str {
        &self.delivery.body
    }
    pub fn is_expired(&self) -> bool {
        self.delivery
            .expires_ms
            .is_some_and(|at| !matches!(now_ms(), Ok(now) if now < at))
    }
}

/// Sequential client. Interrupting an exchange closes the connection to avoid
/// treating a late response as the answer to the next operation.
pub struct UnixMailbox {
    stream: Option<UnixStream>,
    identity: Arc<()>,
}

impl UnixMailbox {
    pub fn new(stream: UnixStream) -> Self {
        Self {
            stream: Some(stream),
            identity: Arc::new(()),
        }
    }

    async fn exchange(&mut self, command: Command) -> Result<Response> {
        let mut stream = self.stream.take().ok_or(Error::Unavailable)?;
        write(&mut stream, command).await?;
        let response = read(&mut stream).await?.ok_or(Error::Unavailable)?;
        self.stream = Some(stream);
        match response {
            Response::Denied => Err(Error::Denied),
            Response::Full => Err(Error::Full),
            Response::Conflict => Err(Error::Conflict),
            Response::Unavailable => Err(Error::Unavailable),
            Response::Timeout => Err(Error::Timeout),
            Response::Invalid => Err(Error::InvalidInput),
            other => Ok(other),
        }
    }

    pub async fn send_with_ttl(&mut self, to: &str, body: &str, ttl: Duration) -> Result<u64> {
        if !valid_label(to) || body.len() > BODY {
            return Err(Error::InvalidInput);
        }
        let expires_ms = now_ms()?
            .checked_add(duration_ms(ttl, MAX_TTL)?)
            .ok_or(Error::InvalidInput)?;
        match self
            .exchange(Command::Send {
                to: to.into(),
                body: body.into(),
                expires_ms,
            })
            .await?
        {
            Response::Sent(id) => Ok(id),
            _ => Err(Error::Protocol),
        }
    }

    /// A timeout returned by the host leaves the connection usable.
    pub async fn recv(&mut self, wait: Duration) -> Result<UnixMessage> {
        let wait_ms = duration_ms(wait, MAX_WAIT)?;
        let Response::Received(delivery) = self.exchange(Command::Receive { wait_ms }).await?
        else {
            return Err(Error::Protocol);
        };
        if ![&delivery.from, &delivery.to, &delivery.tenant]
            .into_iter()
            .all(|v| valid_label(v))
            || delivery.body.len() > BODY
            || delivery.id == 0
        {
            return Err(Error::Protocol);
        }
        let message = UnixMessage {
            delivery,
            owner: self.identity.clone(),
            settled: false,
        };
        if message.is_expired() {
            return Err(Error::Timeout);
        }
        Ok(message)
    }

    fn check_request(&self, request: &UnixMessage) -> Result<()> {
        if !Arc::ptr_eq(&request.owner, &self.identity) || request.correlation_id().is_some() {
            return Err(Error::Denied);
        }
        if request.settled {
            return Err(Error::Conflict);
        }
        if request.is_expired() {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    pub async fn reply(&mut self, request: &mut UnixMessage, body: &str) -> Result<u64> {
        self.check_request(request)?;
        if body.len() > BODY {
            return Err(Error::InvalidInput);
        }
        match self
            .exchange(Command::Reply {
                id: request.id(),
                body: body.into(),
            })
            .await?
        {
            Response::Sent(id) => {
                request.settled = true;
                Ok(id)
            }
            _ => Err(Error::Protocol),
        }
    }

    /// Release a pending request without replying. Dropping a message locally
    /// does not notify the host.
    pub async fn discard(&mut self, request: &mut UnixMessage) -> Result<()> {
        self.check_request(request)?;
        match self.exchange(Command::Discard { id: request.id() }).await? {
            Response::Discarded => {
                request.settled = true;
                Ok(())
            }
            _ => Err(Error::Protocol),
        }
    }
}

struct Bridge<F> {
    mailbox: Mailbox,
    pending: HashMap<u64, Message>,
    allow: F,
}

impl<F: Fn(UnixAccess, &str) -> bool> Bridge<F> {
    fn receive(&mut self, message: Message) -> Result<Response> {
        if ![&message.from, &message.to, &message.tenant]
            .into_iter()
            .all(|v| valid_label(v))
            || !(self.allow)(UnixAccess::Receive, &message.from)
        {
            return Err(Error::Denied);
        }
        let expires_ms = message
            .expires_at()
            .map(|deadline| {
                let wall = now_ms()?;
                let left = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis();
                if left == 0 {
                    return Err(Error::Timeout);
                }
                wall.checked_add(left.try_into().map_err(|_| Error::Timeout)?)
                    .ok_or(Error::Timeout)
            })
            .transpose()?;
        let delivery = Delivery {
            id: message.id,
            tenant: message.tenant.clone(),
            from: message.from.clone(),
            to: message.to.clone(),
            correlation_id: message.correlation_id,
            expires_ms,
            body: message.body.clone(),
        };
        if message.correlation_id.is_none() {
            self.pending.insert(message.id, message);
        }
        Ok(Response::Received(delivery))
    }

    async fn execute(&mut self, command: Command) -> Result<Response> {
        match command {
            Command::Send {
                to,
                body,
                expires_ms,
            } => {
                if !valid_label(&to) || body.len() > BODY {
                    return Err(Error::InvalidInput);
                }
                if !(self.allow)(UnixAccess::Send, &to) {
                    return Err(Error::Denied);
                }
                let ttl = expires_ms.saturating_sub(now_ms()?);
                if ttl == 0 {
                    return Err(Error::Timeout);
                }
                if ttl > MAX_TTL {
                    return Err(Error::InvalidInput);
                }
                self.mailbox
                    .send_with_ttl(&to, body, Duration::from_millis(ttl))
                    .map(Response::Sent)
            }
            Command::Receive { wait_ms } => {
                if !(1..=MAX_WAIT).contains(&wait_ms) {
                    return Err(Error::InvalidInput);
                }
                self.pending.retain(|_, item| !item.is_expired());
                if self.pending.len() >= MAX_PENDING {
                    return Err(Error::Full);
                }
                let message = timeout(Duration::from_millis(wait_ms), self.mailbox.recv())
                    .await
                    .map_err(|_| Error::Timeout)?
                    .ok_or(Error::Unavailable)?;
                self.receive(message)
            }
            Command::Reply { id, body } => {
                let request = self.pending.get(&id).ok_or(Error::Denied)?;
                if !(self.allow)(UnixAccess::Reply, &request.from) {
                    return Err(Error::Denied);
                }
                let sent = self.mailbox.reply(request, body)?;
                self.pending.remove(&id);
                Ok(Response::Sent(sent))
            }
            Command::Discard { id } => {
                self.pending.remove(&id).ok_or(Error::Denied)?;
                Ok(Response::Discarded)
            }
        }
    }
}

/// The host authenticates the connection and gives it exactly one bound
/// mailbox. No socket path or identity is accepted from the wire. Dropping
/// this future or losing the stream also drops the mailbox and all requests.
pub async fn serve_mailbox(
    mailbox: Mailbox,
    mut stream: UnixStream,
    allow: impl Fn(UnixAccess, &str) -> bool,
) -> Result<()> {
    let mut bridge = Bridge {
        mailbox,
        pending: HashMap::new(),
        allow,
    };
    while let Some(command) = read::<Command>(&mut stream).await? {
        // This protocol never pipelines requests. Notice disconnection even
        // when the consumer is waiting on an empty inbox.
        let mut unexpected = [0_u8; 1];
        let result = tokio::select! {
            biased;
            read = stream.read(&mut unexpected) => return match read {
                Ok(0) => Ok(()),
                Ok(_) => Err(Error::Protocol),
                Err(_) => Err(Error::Unavailable),
            },
            result = bridge.execute(command) => result,
        };
        let response = match result {
            Ok(response) => response,
            Err(Error::Denied) => Response::Denied,
            Err(Error::InvalidInput) => Response::Invalid,
            Err(Error::Conflict) => Response::Conflict,
            Err(Error::Full) => Response::Full,
            Err(Error::Timeout) => Response::Timeout,
            Err(_) => Response::Unavailable,
        };
        write(&mut stream, response).await?;
    }
    Ok(())
}

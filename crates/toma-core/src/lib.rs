//! Runtime contracts. Provider-specific wire types belong in integrations.
mod json;
mod usage;
pub use json::parse_unique_json;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
pub use usage::TokenUsage;

pub type Result<T> = std::result::Result<T, Error>;

/// The same bounded opaque task ID is used for local and durable delegation.
pub fn valid_task_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum Error {
    #[error("invalid configuration: {0}")]
    Config(String),
    #[error("operation denied")]
    Denied,
    #[error("unknown capability: {0}")]
    Unknown(String),
    #[error("invalid tool input")]
    InvalidInput,
    #[error("output failed validation")]
    InvalidOutput,
    #[error("model does not support required capabilities")]
    UnsupportedModel,
    #[error("stream text limit reached")]
    StreamLimit,
    #[error("invalid model or protocol response")]
    Protocol,
    #[error("execution limit reached")]
    StepLimit,
    #[error("current exchange exceeds model context budget")]
    ContextLimit,
    #[error("model token or cost allowance exhausted")]
    BudgetExceeded,
    #[error("model reservation ledger full")]
    BudgetCapacity,
    #[error("run timed out")]
    Timeout,
    #[error("cancelled")]
    Cancelled,
    #[error("tool failed")]
    Tool,
    #[error("sandbox rejected or stopped the operation")]
    Sandbox,
    #[error("model failed")]
    Model,
    #[error("run revision conflict")]
    Conflict,
    #[error("invalid run transition")]
    InvalidTransition,
    #[error("run storage failure")]
    Storage,
    #[error("mailbox unavailable")]
    Unavailable,
    #[error("mailbox full")]
    Full,
}

/// Supplied by the authenticated host, never inferred from model output.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Scope {
    pub tenant: String,
    pub subject: String,
    pub session: String,
}
impl Scope {
    pub fn new(tenant: &str, subject: &str, session: &str) -> Result<Self> {
        if [tenant, subject, session]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            return Err(Error::Config("empty scope".into()));
        }
        Ok(Self {
            tenant: tenant.into(),
            subject: subject.into(),
            session: session.into(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Reply {
    Call(ToolCall),
    Final(Value),
}

/// A host-provided input. Byte buffers are never interpreted as paths.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub enum MediaSource {
    Url(String),
    FileId(String),
    Bytes { mime: String, data: Vec<u8> },
}

// Avoid exposing signed URLs, uploaded handles or media in diagnostic output.
impl std::fmt::Debug for MediaSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MediaSource([redacted])")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageDetail {
    Auto,
    Low,
    High,
    Original,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ContentPart {
    Text(String),
    Image {
        source: MediaSource,
        detail: ImageDetail,
    },
    File {
        source: MediaSource,
        filename: Option<String>,
    },
    Audio(MediaSource),
    Video(MediaSource),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Turn {
    User(String),
    UserParts(Vec<ContentPart>),
    Assistant(Reply),
    ToolResult { call_id: String, output: Value },
}

/// Each call is adjacent to its result, including when tools ran concurrently.
/// IDs are scoped to a single exchange.
pub fn validate_tool_steps(steps: &[Turn]) -> Result<()> {
    let (pairs, tail) = steps.as_chunks::<2>();
    let mut ids = std::collections::HashSet::new();
    if !tail.is_empty()
        || !pairs.iter().all(|pair| {
            matches!(pair,
                [Turn::Assistant(Reply::Call(call)), Turn::ToolResult { call_id, .. }]
                if call.id == *call_id && !call_id.trim().is_empty() && ids.insert(call_id)
            )
        })
    {
        return Err(Error::Protocol);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Action {
    CallModel,
    CallTool(ToolCall),
    /// A host-defined proposal. Never dispatch via the ordinary tool registry.
    RequestWrite {
        call: ToolCall,
        version: String,
    },
    Complete(Value),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionKind {
    Model,
    Tool,
    Write,
    Complete,
}
impl Action {
    pub fn kind(&self) -> ActionKind {
        match self {
            Self::CallModel => ActionKind::Model,
            Self::CallTool(_) => ActionKind::Tool,
            Self::RequestWrite { .. } => ActionKind::Write,
            Self::Complete(_) => ActionKind::Complete,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunStatus {
    Running,
    /// A single ToolLoop action yielded. The host must still check storage.
    Paused,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
}

/// Origin of a successful activation in this run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillMode {
    Always,
    OnDemand,
    Explicit,
}

/// Events contain metadata only. Model text, tool inputs and outputs stay in the run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventKind {
    Started,
    Proposed(ActionKind),
    ToolStarted {
        name: String,
    },
    ToolFinished {
        name: String,
    },
    ContextTrimmed {
        dropped_pairs: usize,
        bytes: usize,
    },
    TokensEstimated {
        input: usize,
        reserve_output: usize,
        window: usize,
    },
    ModelReserved {
        input: u64,
        output_cap: u64,
        cost_units: u64,
    },
    TokensReported(TokenUsage),
    /// A trusted in-process observer may see the name. Audit drops it.
    SkillActivated {
        name: String,
        mode: SkillMode,
    },
    PlanUpdated {
        items: usize,
        completed: usize,
        active: bool,
    },
    ModelFinished,
    /// A read-only validation of an already committed output.
    OutputRecoveryRequested,
    /// Inspect a pending final output for a host decision, without exposing it.
    OutputReviewRequested,
    /// Attempt to reserve a previously approved write, not proof of dispatch.
    WriteRequested,
    /// Read-only receipt reconciliation. Never authorizes a retry.
    WriteLookupRequested,
    /// Ask the host to disclose only a terminal status to the model.
    WriteStatusRequested,
    Ended(RunStatus),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunEvent {
    pub run_id: u64,
    pub sequence: u64,
    pub step: u32,
    pub kind: EventKind,
}
#[derive(Clone)]
pub struct RunReport {
    pub id: u64,
    pub status: RunStatus,
    pub steps: u32,
    pub events: Vec<RunEvent>,
    pub output: Result<Value>,
}

impl std::fmt::Debug for RunReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunReport")
            .field("id", &self.id)
            .field("status", &self.status)
            .field("steps", &self.steps)
            .field("event_count", &self.events.len())
            .finish_non_exhaustive()
    }
}

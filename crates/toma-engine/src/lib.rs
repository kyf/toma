//! Execution strategies are trusted, synchronous decision functions. They receive no executor.
use toma_core::{Action, Error, Reply, Result, Turn};

pub trait Strategy: Send + Sync {
    fn decide(&self, history: &[Turn]) -> Result<Action>;

    /// Final delivery requires an explicit, durable host decision.
    /// The runtime rejects ordinary execution of such strategies.
    fn requires_output_approval(&self) -> bool {
        false
    }

    /// Stateful approvals require an explicit durable host entry point.
    fn requires_checkpoint(&self) -> bool {
        self.requires_output_approval()
    }

    /// A strategy can hide tool declarations from a model. History is unchanged.
    /// Runtime still checks the complete allowlist for every proposed tool call.
    fn offer_model_tools(&self) -> bool {
        true
    }

    /// Opt out when model text is an intermediate value. A strategy cannot
    /// override stricter redaction required by output contracts or policies.
    fn allow_text_previews(&self) -> bool {
        true
    }
}

pub struct ToolLoop;
impl Strategy for ToolLoop {
    fn decide(&self, history: &[Turn]) -> Result<Action> {
        match history.last().ok_or(Error::Protocol)? {
            Turn::User(_) | Turn::UserParts(_) | Turn::ToolResult { .. } => Ok(Action::CallModel),
            Turn::Assistant(Reply::Call(call)) => Ok(Action::CallTool(call.clone())),
            Turn::Assistant(Reply::Final(value)) => Ok(Action::Complete(value.clone())),
        }
    }
}

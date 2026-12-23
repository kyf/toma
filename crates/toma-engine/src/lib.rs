//! Execution strategies are trusted, synchronous decision functions. They receive no executor.
use toma_core::{Action, Error, Reply, Result, Turn};

pub trait Strategy: Send + Sync {
    fn decide(&self, history: &[Turn]) -> Result<Action>;
}

pub struct ToolLoop;
impl Strategy for ToolLoop {
    fn decide(&self, history: &[Turn]) -> Result<Action> {
        match history.last().ok_or(Error::Protocol)? {
            Turn::User(_) | Turn::ToolResult { .. } => Ok(Action::CallModel),
            Turn::Assistant(Reply::Call(call)) => Ok(Action::CallTool(call.clone())),
            Turn::Assistant(Reply::Final(value)) => Ok(Action::Complete(value.clone())),
        }
    }
}

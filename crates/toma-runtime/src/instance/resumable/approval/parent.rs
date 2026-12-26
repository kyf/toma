//! The authorization and dispatch protocol is shared. Each parent keeps
//! its own atomic transition and transcript format.
use super::super::workflow;
use super::{
    AgentInstance, LoopChange, LoopPhase, LoopState, LoopStore, RunKey, RunState, Transition,
};
use crate::Checkpoint;
use serde_json::Value;
use toma_core::{ActionKind, Error, Result};
use toma_storage::{WorkflowChange, WorkflowPhase, WorkflowState, WorkflowStore};

pub(super) enum Parent<'a> {
    Loop(&'a dyn LoopStore, LoopState),
    Workflow(&'a dyn WorkflowStore, WorkflowState),
}

impl Parent<'_> {
    pub(super) fn ready(&self) -> bool {
        match self {
            Self::Loop(_, s) => s.phase() == LoopPhase::Ready,
            Self::Workflow(_, s) => s.phase() == WorkflowPhase::Ready,
        }
    }
    pub(super) fn checkpoint(&self) -> Checkpoint {
        match self {
            Self::Loop(_, s) => s.into(),
            Self::Workflow(_, s) => s.into(),
        }
    }
    pub(super) fn pending_write(&self) -> Option<RunState> {
        match self {
            Self::Loop(_, s) => s.pending_write(),
            Self::Workflow(_, s) => s.pending_write(),
        }
    }
    pub(super) fn pending_write_status(&self) -> Option<Value> {
        match self {
            Self::Loop(_, s) => s.pending_write_status(),
            Self::Workflow(_, s) => s.pending_write_status(),
        }
    }

    pub(super) async fn verify(&self, key: &RunKey, root: &AgentInstance<'_>) -> Result<()> {
        let matches = match self {
            Self::Loop(db, s) => {
                if db.load_loop(key).await?.as_ref() != Some(s) {
                    return Err(Error::Conflict);
                }
                root.loop_plan(*db).await? == *s.plan()
            }
            Self::Workflow(db, s) => {
                if db.load_workflow(key).await?.as_ref() != Some(s) {
                    return Err(Error::Conflict);
                }
                root.execution_plan(*db, true).await? == *s.plan()
            }
        };
        if !matches {
            return Err(Error::Denied);
        }
        Ok(())
    }

    pub(super) async fn change(
        &self,
        key: &RunKey,
        transition: Transition,
        max_steps: u32,
        expires_at_ms: u64,
    ) -> Result<Self> {
        match self {
            Self::Loop(db, current) => {
                let change = match transition {
                    Transition::ReserveWrite => LoopChange::ReserveWrite {
                        max_steps,
                        expires_at_ms,
                    },
                    Transition::Complete { receipt } => LoopChange::ConfirmWrite { receipt },
                    transition => LoopChange::WriteApproval {
                        transition,
                        max_steps,
                        expires_at_ms,
                    },
                };
                let saved = db.change_loop(key, Some(current), change.clone()).await?;
                if saved != LoopState::advance(key, Some(current), Some(current), change)? {
                    return Err(Error::Storage);
                }
                Ok(Self::Loop(*db, saved))
            }
            Self::Workflow(db, current) => {
                let change = WorkflowChange::Write {
                    transition,
                    max_steps,
                    expires_at_ms,
                };
                let saved = workflow::commit(*db, key, Some(current), change).await?;
                Ok(Self::Workflow(*db, saved))
            }
        }
    }

    pub(super) async fn share(
        &self,
        key: &RunKey,
        root: &AgentInstance<'_>,
        max_steps: u32,
        expires_at_ms: u64,
    ) -> Result<(u64, u32, Option<ActionKind>)> {
        match self {
            Self::Loop(db, s) => {
                let change = LoopChange::ShareWriteStatus {
                    max_steps,
                    expires_at_ms,
                };
                let saved = db.change_loop(key, Some(s), change.clone()).await?;
                if saved != LoopState::advance(key, Some(s), Some(s), change)? {
                    return Err(Error::Storage);
                }
                Ok((saved.revision(), saved.steps(), saved.next_action()))
            }
            Self::Workflow(db, s) => {
                let next = root
                    .session
                    .agent
                    .strategy()
                    .decide(&s.history_with_write_status()?)?
                    .kind();
                let change = WorkflowChange::ShareWriteStatus {
                    next,
                    max_steps,
                    expires_at_ms,
                };
                let saved = workflow::commit(*db, key, Some(s), change).await?;
                Ok((saved.revision(), saved.steps(), saved.next_action()))
            }
        }
    }
}

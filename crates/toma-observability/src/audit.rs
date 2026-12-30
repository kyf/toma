//! Text-free, versioned projections for an authorized audit sink.
//! Always assign local surrogate IDs. Never encode credentials or raw user data as IDs.
use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;
use toma_core::{ActionKind, Error, EventKind, Result, RunEvent, RunStatus};

/// Opaque references assigned by the host. A producer identifies one process lifetime.
/// A run is identified by (producer, run_id); sequence is local to that run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditContext {
    pub producer: NonZeroU64,
    pub tenant: NonZeroU64,
    pub subject: NonZeroU64,
    pub root_task: NonZeroU64,
    pub operation: NonZeroU64,
}

impl AuditContext {
    pub fn new(
        producer: u64,
        tenant: u64,
        subject: u64,
        root_task: u64,
        operation: u64,
    ) -> Result<Self> {
        let assigned = |id| NonZeroU64::new(id).ok_or(Error::InvalidInput);
        Ok(Self {
            producer: assigned(producer)?,
            tenant: assigned(tenant)?,
            subject: assigned(subject)?,
            root_task: assigned(root_task)?,
            operation: assigned(operation)?,
        })
    }

    /// Project only an explicit list of numeric measurements and enum codes.
    /// The exhaustive match requires a privacy decision for each new event variant.
    pub fn project(self, event: &RunEvent) -> AuditEvent {
        let kind = match &event.kind {
            EventKind::Started => AuditKind::Started,
            EventKind::Proposed(action) => AuditKind::Proposed { action: *action },
            EventKind::ToolStarted { name: _ } => AuditKind::ToolStarted,
            EventKind::ToolFinished { name: _ } => AuditKind::ToolFinished,
            EventKind::ContextTrimmed {
                dropped_pairs,
                bytes,
            } => AuditKind::ContextTrimmed {
                dropped_pairs: *dropped_pairs,
                bytes: *bytes,
            },
            EventKind::TokensEstimated {
                input,
                reserve_output,
                window,
            } => AuditKind::TokensEstimated {
                input: *input,
                reserve_output: *reserve_output,
                window: *window,
            },
            EventKind::ModelReserved {
                input,
                output_cap,
                cost_units,
            } => AuditKind::ModelReserved {
                input: *input,
                output_cap: *output_cap,
                cost_units: *cost_units,
            },
            EventKind::TokensReported(usage) => AuditKind::TokensReported { usage: *usage },
            EventKind::SkillActivated { mode, .. } => AuditKind::SkillActivated { mode: *mode },
            EventKind::PlanUpdated {
                items,
                completed,
                active,
            } => AuditKind::PlanUpdated {
                items: *items,
                completed: *completed,
                active: *active,
            },
            EventKind::ModelFinished => AuditKind::ModelFinished,
            EventKind::OutputRecoveryRequested => AuditKind::OutputRecoveryRequested,
            EventKind::OutputReviewRequested => AuditKind::OutputReviewRequested,
            EventKind::WriteRequested => AuditKind::WriteRequested,
            EventKind::WriteLookupRequested => AuditKind::WriteLookupRequested,
            EventKind::WriteStatusRequested => AuditKind::WriteStatusRequested,
            EventKind::Ended(status) => AuditKind::Ended { status: *status },
        };
        AuditEvent {
            version: 1,
            context: self,
            run_id: event.run_id,
            sequence: event.sequence,
            step: event.step,
            kind,
        }
    }
}

/// A sanitized record, independent from sensitive run history and tool identifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditEvent {
    pub version: u8,
    pub context: AuditContext,
    pub run_id: u64,
    pub sequence: u64,
    pub step: u32,
    pub kind: AuditKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AuditKind {
    Started,
    Proposed {
        action: ActionKind,
    },
    ToolStarted,
    ToolFinished,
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
    TokensReported {
        usage: toma_core::TokenUsage,
    },
    SkillActivated {
        mode: toma_core::SkillMode,
    },
    PlanUpdated {
        items: usize,
        completed: usize,
        active: bool,
    },
    ModelFinished,
    OutputRecoveryRequested,
    OutputReviewRequested,
    WriteRequested,
    WriteLookupRequested,
    WriteStatusRequested,
    Ended {
        status: RunStatus,
    },
}

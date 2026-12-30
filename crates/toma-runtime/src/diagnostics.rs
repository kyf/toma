//! Keep operational metadata separate from the opt-in, sanitized content channel.
use super::*;
use log::{Level, debug, info, trace};

/// Never format the Error itself. Config and Unknown can contain user input.
pub(super) fn failure(err: &Error) -> (Level, &'static str) {
    use Error::*;
    match err {
        Config(_) => (Level::Warn, "config"),
        Denied => (Level::Warn, "denied"),
        Unknown(_) => (Level::Warn, "unknown"),
        InvalidInput => (Level::Warn, "invalid_input"),
        InvalidOutput => (Level::Warn, "invalid_output"),
        UnsupportedModel => (Level::Warn, "unsupported_model"),
        StreamLimit => (Level::Warn, "stream_limit"),
        Protocol => (Level::Error, "protocol"),
        StepLimit => (Level::Warn, "step_limit"),
        ContextLimit => (Level::Warn, "context_limit"),
        BudgetExceeded => (Level::Warn, "budget_exceeded"),
        BudgetCapacity => (Level::Warn, "budget_capacity"),
        Timeout => (Level::Warn, "timeout"),
        Cancelled => (Level::Info, "cancelled"),
        Tool => (Level::Error, "tool"),
        Sandbox => (Level::Error, "sandbox"),
        Model => (Level::Error, "model"),
        Conflict => (Level::Warn, "conflict"),
        InvalidTransition => (Level::Warn, "invalid_transition"),
        Storage => (Level::Error, "storage"),
        Unavailable => (Level::Error, "unavailable"),
        Full => (Level::Warn, "full"),
    }
}

impl Journal<'_> {
    pub(super) fn end<T>(&mut self, status: RunStatus, result: &Result<T>) {
        if let Err(err) = result {
            let (level, code) = failure(err);
            log::log!(
                target: "toma::runtime", level,
                "run={} step={} event=run_failed code={} elapsed_ms={}",
                self.id, self.step, code, self.started.elapsed().as_millis(),
            );
        }
        self.record(EventKind::Ended(status));
    }
    pub(super) fn diagnose(&self, kind: &EventKind) {
        use EventKind::*;
        let run = self.id;
        let step = self.step;
        match kind {
            Started => {
                info!(
                    target: "toma::runtime",
                    "run={run} step={step} event=run_started streaming={} checkpoint={}",
                    self.previews.is_some(), self.checkpoint.is_some(),
                )
            }
            Ended(status) => {
                info!(
                    target: "toma::runtime",
                    "run={run} step={step} event=run_ended status={status:?} elapsed_ms={}",
                    self.started.elapsed().as_millis(),
                )
            }
            Proposed(action) => {
                trace!(target: "toma::runtime", "run={run} step={step} event=proposed action={action:?}")
            }
            ToolStarted { .. } => {
                debug!(target: "toma::tool", "run={run} step={step} event=tool_started")
            }
            ToolFinished { .. } => {
                debug!(target: "toma::tool", "run={run} step={step} event=tool_finished")
            }
            ContextTrimmed {
                dropped_pairs,
                bytes,
            } => {
                debug!(
                    target: "toma::context",
                    "run={run} step={step} event=context_trimmed dropped_pairs={dropped_pairs} bytes={bytes}"
                )
            }
            TokensEstimated {
                input,
                reserve_output,
                window,
            } => {
                trace!(
                    target: "toma::context",
                    "run={run} step={step} event=tokens_estimated input={input} reserve_output={reserve_output} window={window}"
                )
            }
            ModelReserved {
                input,
                output_cap,
                cost_units,
            } => {
                debug!(
                    target: "toma::model",
                    "run={run} step={step} event=model_reserved input={input} output_cap={output_cap} cost_units={cost_units}"
                )
            }
            TokensReported(u) => {
                debug!(
                    target: "toma::model",
                    "run={run} step={step} event=tokens_reported input={} output={} cached_input={:?} reasoning_output={:?}",
                    u.input, u.output, u.cached_input, u.reasoning_output,
                )
            }
            SkillActivated { mode, .. } => {
                debug!(target: "toma::skill", "run={run} step={step} event=skill_activated mode={mode:?}")
            }
            PlanUpdated {
                items,
                completed,
                active,
            } => {
                debug!(
                    target: "toma::tool",
                    "run={run} step={step} event=plan_updated items={items} completed={completed} active={active}"
                )
            }
            ModelFinished => {
                trace!(target: "toma::model", "run={run} step={step} event=model_finished")
            }
            OutputRecoveryRequested => {
                debug!(target: "toma::runtime", "run={run} step={step} event=output_recovery_requested")
            }
            OutputReviewRequested => {
                debug!(target: "toma::runtime", "run={run} step={step} event=output_review_requested")
            }
            WriteRequested => {
                debug!(target: "toma::write", "run={run} step={step} event=write_requested")
            }
            WriteLookupRequested => {
                debug!(target: "toma::write", "run={run} step={step} event=write_lookup_requested")
            }
            WriteStatusRequested => {
                debug!(target: "toma::write", "run={run} step={step} event=write_status_requested")
            }
        }
    }
}

//! A progress checklist grants no permissions or workflow transitions.
use super::*;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Pending,
    InProgress,
    Completed,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanItem {
    pub step: String,
    pub status: PlanStatus,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanUpdate {
    pub explanation: Option<String>,
    pub plan: Vec<PlanItem>,
}
pub(super) type PlanSink = dyn Fn(&Scope, u64, &PlanUpdate) -> Result<()> + Send + Sync;
impl Runtime {
    /// The trusted, non-blocking UI sink receives untrusted plan text.
    pub fn plan_updates(
        self,
        name: &str,
        sink: impl Fn(&Scope, u64, &PlanUpdate) -> Result<()> + Send + Sync + 'static,
    ) -> Result<Self> {
        let input_schema =
            serde_json::to_value(schemars::schema_for!(PlanUpdate)).map_err(|_| Error::Protocol)?;
        let description = "Report a complete progress checklist with at most one in_progress step. This updates progress only.";
        let spec = ToolSpec {
            name: name.into(),
            description: description.into(),
            input_schema,
        };
        self.register(spec, Binding::Plan(Box::new(sink)))
    }
}
pub(super) fn publish(
    scope: &Scope,
    journal: &mut Journal<'_>,
    sink: &PlanSink,
    args: Value,
) -> Result<Value> {
    let run = journal.id;
    let step = journal.step;
    let reject = |reason: &'static str| {
        log::warn!(target: "toma::plan",
            "run={run} step={step} event=plan_rejected reason={reason}");
        Error::InvalidInput
    };
    let update: PlanUpdate = serde_json::from_value(args).map_err(|_| reject("schema"))?;
    if !(1..=32).contains(&update.plan.len())
        || update.explanation.as_ref().is_some_and(|v| v.len() > 2048)
    {
        return Err(reject("size_limit"));
    }
    let mut active = 0;
    let mut completed = 0;
    let mut seen = HashSet::new();
    for item in &update.plan {
        if item.step.trim().is_empty() || item.step.len() > 512 || !seen.insert(item.step.trim()) {
            return Err(reject("invalid_or_duplicate_step"));
        }
        match item.status {
            PlanStatus::Pending => {}
            PlanStatus::Completed => completed += 1,
            PlanStatus::InProgress => active += 1,
        }
    }
    if active > 1 {
        return Err(reject("multiple_active_steps"));
    }
    log::trace!(target: "toma::plan",
        "run={run} step={step} event=plan_validated items={} explanation={}",
        update.plan.len(), update.explanation.is_some());
    sink(scope, journal.id, &update).inspect_err(|err| {
        let (level, code) = diagnostics::failure(err);
        log::log!(target: "toma::plan", level, "run={run} step={step} event=plan_sink_failed code={code}");
    })?;
    log::debug!(target: "toma::plan",
        "run={run} step={step} event=plan_published items={} completed={completed} active={active} pending={}",
        update.plan.len(), update.plan.len()-completed-active);
    if log::log_enabled!(target: "toma::plan", log::Level::Trace) {
        for (index, item) in update.plan.iter().enumerate() {
            log::trace!(target: "toma::plan",
                "run={run} step={step} event=plan_item index={} status={:?}", index+1, item.status);
        }
    }
    journal.record(EventKind::PlanUpdated {
        items: update.plan.len(),
        completed,
        active: active == 1,
    });
    Ok(serde_json::json!({"recorded":true}))
}

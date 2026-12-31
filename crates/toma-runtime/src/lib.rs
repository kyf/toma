//! Embedded execution. A run owns its history, deadline, policy checks and event sequence.
mod agent;
mod budget;
mod conversation;
mod history;
pub use history::{Attempt, ExchangeView, ToolPreview};
mod diagnostics;
mod discovery;
mod payload;
mod plan;
mod reads;
mod skills;
pub use conversation::ContextStats;
pub use plan::{PlanItem, PlanStatus, PlanUpdate};
mod instance;
mod meter;
use budget::ModelBinding;
pub use budget::TokenBudget;
pub use instance::{
    AgentInstance, AgentTemplate, BatchDelivery, BatchItem, BatchReport, DelegatedResult,
    EventWorker, FlushItem, FlushReport, InstanceCursor, InstanceLimits, InstancePool,
    InstanceQuota, LoopApproval, LoopReport, QueuedEvent, QueuedPage, StagedEvent, StagedPage,
    StoredTeam, TaskStatus, Team, TemplateId, WakeReport, WorkflowApproval, WorkflowReport,
};
pub use meter::{BudgetAccount, ModelBudget, TokenRates};
pub use toma_observability::{
    AuditContext, AuditEvent, AuditKind, LogControl, init_logging, init_logging_from_env,
};
pub use toma_scheduler::EventInbox;
mod output;
mod stream;
mod write;
pub use agent::{Agent, AgentBuilder, AgentDefinition};
pub use stream::Preview;
use tokio::sync::mpsc::Sender;
pub use write::{ApprovalDecision, WriteRun};

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::watch;
use toma_core::*;
use toma_model::{ModelProvider, ModelState, ModelTurn};
use toma_policy::Policy;
use toma_sandbox::Sandbox;
use toma_skill::Skill;
use toma_tool::DynTool;

static NEXT_RUN: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub struct Cancellation(watch::Sender<bool>);
impl Default for Cancellation {
    fn default() -> Self {
        Self(watch::channel(false).0)
    }
}
impl Cancellation {
    pub fn cancel(&self) {
        self.0.send_replace(true);
    }
    /// Wait for cancellation without consuming or resetting the signal.
    pub async fn cancelled(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|cancelled| *cancelled).await;
    }
    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }
}

enum Binding {
    Search(usize),
    Script(skills::Script),
    Plan(Box<plan::PlanSink>),
    Native(Box<dyn DynTool>),
    Isolated(Box<dyn Sandbox>),
}
struct Entry {
    spec: ToolSpec,
    binding: Binding,
    text_limit: Option<usize>,
}

type Observer = dyn Fn(&RunEvent) + Send + Sync;
type Resolve = dyn Fn(&Scope, u64) -> Option<AuditContext> + Send + Sync;
type Emit = dyn Fn(AuditEvent) + Send + Sync;

struct Audit {
    resolve: Box<Resolve>,
    emit: Box<Emit>,
}

// Both checkpoint protocols supply immutable accounting data. The engine
// never needs to infer workflow step counts from the number of history turns.
#[derive(Clone, Copy)]
struct Checkpoint {
    steps: u32,
    remaining: Option<ModelBudget>,
    output_cap: Option<u32>,
}

impl From<&toma_storage::LoopState> for Checkpoint {
    fn from(state: &toma_storage::LoopState) -> Self {
        Self {
            steps: state.steps(),
            remaining: state.remaining_budget(),
            output_cap: state.plan().prices.map(|(_, cap)| cap),
        }
    }
}

impl From<&toma_storage::WorkflowState> for Checkpoint {
    fn from(state: &toma_storage::WorkflowState) -> Self {
        Self {
            steps: state.steps(),
            remaining: state.remaining_budget(),
            output_cap: state.plan().prices.map(|(_, cap)| cap),
        }
    }
}

struct SegmentOptions<'a> {
    previews: Option<&'a Sender<Preview>>,
    control: Option<&'a instance::Control<'a>>,
    checkpoint: Option<Checkpoint>,
}

enum Progress {
    Yield(Turn),
    AwaitingApproval(serde_json::Value),
    Complete(serde_json::Value),
}

struct Segment {
    id: u64,
    status: RunStatus,
    steps: u32,
    events: Vec<RunEvent>,
    output: Result<Progress>,
}

struct Prepared<'a> {
    model: &'a ModelBinding,
    instructions: String,
    specs: Vec<ToolSpec>,
    contract: Option<&'a output::Contract>,
}

struct Journal<'a> {
    started: std::time::Instant,
    id: u64,
    step: u32,
    events: Vec<RunEvent>,
    remaining: Option<ModelBudget>,
    checkpoint: Option<Checkpoint>,
    observer: &'a Observer,
    audit: Option<(AuditContext, &'a Emit)>,
    previews: Option<&'a Sender<Preview>>,
    control: Option<&'a instance::Control<'a>>,
}
impl Journal<'_> {
    fn finish(mut self, output: Result<Progress>) -> Segment {
        let status = match &output {
            Ok(Progress::Complete(_)) => RunStatus::Completed,
            Ok(Progress::Yield(_) | Progress::AwaitingApproval(_)) => RunStatus::Paused,
            Err(Error::Cancelled) => RunStatus::Cancelled,
            Err(Error::Timeout) => RunStatus::TimedOut,
            Err(_) => RunStatus::Failed,
        };
        self.end(status, &output);
        Segment {
            id: self.id,
            status,
            steps: self.step,
            events: self.events,
            output,
        }
    }

    fn check_wait(&self, cancel: &Cancellation, deadline: tokio::time::Instant) -> Result<()> {
        if let Some(control) = self.control {
            control.check_task()?;
        }
        if cancel.is_cancelled() || self.previews.is_some_and(Sender::is_closed) {
            return Err(Error::Cancelled);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    fn record(&mut self, kind: EventKind) {
        self.diagnose(&kind);
        let event = RunEvent {
            run_id: self.id,
            sequence: self.events.len() as u64,
            step: self.step,
            kind,
        };
        (self.observer)(&event);
        if let Some((context, emit)) = self.audit {
            emit(context.project(&event));
        }
        self.events.push(event);
    }
}
pub struct Runtime {
    replay: Option<history::Replay>,
    log_secrets: Vec<String>,
    models: HashMap<String, ModelBinding>,
    tools: HashMap<String, Entry>,
    reads: reads::ReadConfig,
    skills: HashMap<String, Arc<Skill>>,
    registry: skills::Registry,
    outputs: HashMap<String, output::Contract>,
    policies: Vec<Box<dyn Policy>>,
    observer: Arc<Observer>,
    audit: Option<Audit>,
}
impl Runtime {
    pub fn new(model: impl ModelProvider + 'static) -> Self {
        let model = ModelBinding::new(model);
        Self {
            replay: None,
            log_secrets: vec![],
            models: HashMap::from([("default".into(), model)]),
            tools: HashMap::new(),
            reads: reads::ReadConfig::default(),
            skills: HashMap::new(),
            registry: skills::Registry::default(),
            outputs: HashMap::new(),
            policies: vec![],
            observer: Arc::new(|_| {}),
            audit: None,
        }
    }
    pub fn model(mut self, name: &str, model: impl ModelProvider + 'static) -> Result<Self> {
        if name.trim().is_empty() || self.models.contains_key(name) {
            return Err(Error::Config("empty or duplicate model".into()));
        }
        self.models.insert(name.into(), ModelBinding::new(model));
        Ok(self)
    }
    /// Accept JSON values or serialized JSON text. Always validate the typed value before delivery.
    pub fn output<T, F>(mut self, name: &str, accept: F) -> Result<Self>
    where
        T: serde::de::DeserializeOwned + serde::Serialize + schemars::JsonSchema,
        F: Fn(&Scope, &T) -> bool + Send + Sync + 'static,
    {
        if name.trim().is_empty() || self.outputs.contains_key(name) {
            return Err(Error::Config("empty or duplicate output contract".into()));
        }
        self.outputs
            .insert(name.into(), output::Contract::new(accept)?);
        Ok(self)
    }
    pub fn policy(mut self, policy: impl Policy + 'static) -> Self {
        self.policies.push(Box::new(policy));
        self
    }
    pub fn observe(mut self, observer: impl Fn(&RunEvent) + Send + Sync + 'static) -> Self {
        self.observer = Arc::new(observer);
        self
    }

    /// Bind one set of host-assigned aliases to each run. An unresolved binding
    /// denies execution before any model or tool is called. The sink receives
    /// only the allowlisted projection. Both callbacks must be fast and nonblocking.
    /// This does not persist records or replace the trusted raw observer.
    pub fn audit(
        mut self,
        resolve: impl Fn(&Scope, u64) -> Option<AuditContext> + Send + Sync + 'static,
        emit: impl Fn(AuditEvent) + Send + Sync + 'static,
    ) -> Self {
        self.audit = Some(Audit {
            resolve: Box::new(resolve),
            emit: Box::new(emit),
        });
        self
    }
    fn register(mut self, spec: ToolSpec, binding: Binding) -> Result<Self> {
        if spec.name.trim().is_empty() || self.tools.contains_key(&spec.name) {
            return Err(Error::Config("empty or duplicate tool".into()));
        }
        self.tools.insert(
            spec.name.clone(),
            Entry {
                spec,
                binding,
                text_limit: None,
            },
        );
        Ok(self)
    }
    pub fn tool(self, tool: impl DynTool + 'static) -> Result<Self> {
        self.register(tool.spec()?, Binding::Native(Box::new(tool)))
    }
    pub fn sandbox(self, tool: impl Sandbox + 'static) -> Result<Self> {
        self.register(tool.spec(), Binding::Isolated(Box::new(tool)))
    }
    pub fn skill(mut self, skill: Skill) -> Result<Self> {
        if self.skill_description(skill.name()).is_ok() {
            return Err(Error::Config("duplicate skill".into()));
        }
        self.skills.insert(skill.name().into(), Arc::new(skill));
        Ok(self)
    }
    pub async fn run(&self, agent: &Agent, scope: &Scope, input: &str) -> RunReport {
        self.run_with(agent, scope, input, &Cancellation::default())
            .await
    }
    /// Supply ordered text/media content to a capable model without altering text runs.
    pub async fn run_parts(
        &self,
        agent: &Agent,
        scope: &Scope,
        parts: Vec<ContentPart>,
    ) -> RunReport {
        self.run_history(
            agent,
            scope,
            vec![Turn::UserParts(parts)],
            &Cancellation::default(),
            None,
            None,
        )
        .await
    }
    pub async fn run_parts_stream(
        &self,
        agent: &Agent,
        scope: &Scope,
        parts: Vec<ContentPart>,
        cancel: &Cancellation,
        previews: Sender<Preview>,
    ) -> RunReport {
        self.run_history(
            agent,
            scope,
            vec![Turn::UserParts(parts)],
            cancel,
            Some(&previews),
            None,
        )
        .await
    }
    pub async fn run_with(
        &self,
        agent: &Agent,
        scope: &Scope,
        input: &str,
        cancel: &Cancellation,
    ) -> RunReport {
        self.run_history(
            agent,
            scope,
            vec![Turn::User(input.into())],
            cancel,
            None,
            None,
        )
        .await
    }
    /// Consume previews concurrently. Dropping the receiver cancels this run.
    pub async fn run_stream(
        &self,
        agent: &Agent,
        scope: &Scope,
        input: &str,
        cancel: &Cancellation,
        previews: Sender<Preview>,
    ) -> RunReport {
        self.run_history(
            agent,
            scope,
            vec![Turn::User(input.into())],
            cancel,
            Some(&previews),
            None,
        )
        .await
    }
    async fn run_history(
        &self,
        agent: &Agent,
        scope: &Scope,
        mut history: Vec<Turn>,
        cancel: &Cancellation,
        previews: Option<&Sender<Preview>>,
        control: Option<&instance::Control<'_>>,
    ) -> RunReport {
        self.run_exchange(
            agent,
            scope,
            (&mut history, &mut ModelState::default()),
            cancel,
            previews,
            control,
        )
        .await
    }

    async fn run_exchange(
        &self,
        agent: &Agent,
        scope: &Scope,
        exchange: (&mut Vec<Turn>, &mut ModelState),
        cancel: &Cancellation,
        previews: Option<&Sender<Preview>>,
        control: Option<&instance::Control<'_>>,
    ) -> RunReport {
        let segment = self
            .run_segment(
                agent,
                scope,
                exchange,
                cancel,
                SegmentOptions {
                    previews,
                    control,
                    checkpoint: None,
                },
            )
            .await;
        RunReport {
            id: segment.id,
            status: segment.status,
            steps: segment.steps,
            events: segment.events,
            output: segment.output.and_then(|progress| match progress {
                Progress::Complete(value) => Ok(value),
                Progress::Yield(_) | Progress::AwaitingApproval(_) => Err(Error::InvalidTransition),
            }),
        }
    }

    fn open_journal<'a>(
        &'a self,
        agent: &Agent,
        scope: &Scope,
        options: SegmentOptions<'a>,
    ) -> Journal<'a> {
        let SegmentOptions {
            previews,
            control,
            checkpoint,
        } = options;
        let id = NEXT_RUN.fetch_add(1, Ordering::Relaxed);
        let audit = self
            .audit
            .as_ref()
            .and_then(|a| (a.resolve)(scope, id).map(|context| (context, a.emit.as_ref())));
        let mut journal = Journal {
            started: std::time::Instant::now(),
            id,
            step: checkpoint.map_or(0, |state| state.steps),
            events: vec![],
            remaining: checkpoint.map_or(agent.definition.run_budget, |state| state.remaining),
            checkpoint,
            observer: &*self.observer,
            audit,
            previews,
            control,
        };
        journal.record(EventKind::Started);
        journal
    }

    async fn run_segment(
        &self,
        agent: &Agent,
        scope: &Scope,
        exchange: (&mut Vec<Turn>, &mut ModelState),
        cancel: &Cancellation,
        options: SegmentOptions<'_>,
    ) -> Segment {
        let previews = options.previews;
        let control = options.control;
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(agent.definition.timeout_ms);
        let deadline = control.map_or(deadline, |limits| deadline.min(limits.deadline()));
        let mut journal = self.open_journal(agent, scope, options);
        let output = if self.audit.is_some() && journal.audit.is_none() {
            Err(Error::Denied)
        } else {
            tokio::select! {
                biased;
                _=cancel.cancelled()=>Err(Error::Cancelled),
                error=async {
                    match control {
                        Some(control) => control.task_stopped().await,
                        None => std::future::pending().await,
                    }
                }=>Err(error),
                _=stream::disconnected(previews)=>Err(Error::Cancelled),
                _=tokio::time::sleep_until(deadline)=>Err(Error::Timeout),
                result=self.execute(agent,scope,exchange,&mut journal,cancel,deadline)=>result,
            }
        };
        journal.finish(output)
    }
    // Host callbacks can cancel a turn or revoke a permission synchronously.
    // Check the exact action again immediately before entering the provider or
    // handing a result to the caller. Avoid copying payloads without a policy.
    fn before_dispatch(
        &self,
        scope: &Scope,
        journal: &Journal<'_>,
        cancel: &Cancellation,
        deadline: tokio::time::Instant,
        action: impl FnOnce() -> Action,
    ) -> Result<()> {
        journal.check_wait(cancel, deadline)?;
        if let Some(control) = journal.control {
            control.check_active(scope)?;
        }
        if !self.policies.is_empty() {
            let action = action();
            if !self.policies.iter().all(|p| p.allows(scope, &action)) {
                log::warn!(
                    target: "toma::policy",
                    "run={} step={} event=policy_denied action={:?}",
                    journal.id, journal.step, action.kind(),
                );
                return Err(Error::Denied);
            }
        }
        journal.check_wait(cancel, deadline)
    }

    // A cached spec describes the plan, but its live binding may have been revoked.
    fn check_tool_binding(&self, scope: &Scope, name: &str) -> Result<()> {
        let entry = self.tools.get(name).ok_or(Error::Denied)?;
        if let Binding::Native(tool) = &entry.binding {
            tool.check_binding(scope)?;
        }
        Ok(())
    }

    fn check_offers(&self, scope: &Scope, offered: &[ToolSpec]) -> Result<()> {
        offered
            .iter()
            .try_for_each(|spec| self.check_tool_binding(scope, &spec.name))
    }

    fn prepare(&self, def: &AgentDefinition) -> Result<Prepared<'_>> {
        let model = self
            .models
            .get(&def.model)
            .ok_or_else(|| Error::Unknown(def.model.clone()))?;
        let mut instructions = def.instructions.clone();
        let contract = def
            .output
            .as_ref()
            .map(|name| {
                self.outputs
                    .get(name)
                    .ok_or_else(|| Error::Unknown(name.clone()))
            })
            .transpose()?;
        if let Some(contract) = contract {
            instructions.push_str(skills::PREFIX);
            instructions.push_str(&contract.schema);
        }
        let mut specs = vec![];
        for name in def.tools.iter().chain(&def.isolated_tools) {
            let entry = self
                .tools
                .get(name)
                .ok_or_else(|| Error::Unknown(name.clone()))?;
            if def.isolated_tools.contains(name)
                != matches!(entry.binding, Binding::Isolated(_) | Binding::Script(_))
            {
                return Err(Error::Denied);
            }
            if let Binding::Script(script) = &entry.binding {
                if !def.declares(&script.skill) {
                    return Err(Error::Denied);
                }
                continue;
            }
            specs.push(entry.spec.clone());
        }

        Ok(Prepared {
            model,
            instructions,
            specs,
            contract,
        })
    }

    async fn execute(
        &self,
        agent: &Agent,
        scope: &Scope,
        (history, state): (&mut Vec<Turn>, &mut ModelState),
        journal: &mut Journal<'_>,
        cancel: &Cancellation,
        deadline: tokio::time::Instant,
    ) -> Result<Progress> {
        if [&scope.tenant, &scope.subject, &scope.session]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            return Err(Error::Denied);
        }
        let approval = agent.strategy().requires_output_approval();
        if (approval || agent.strategy().requires_checkpoint()) && journal.checkpoint.is_none() {
            return Err(Error::Denied);
        }
        let def = &agent.definition;
        let mut prepared = self.prepare(def)?;
        let mut skills =
            skills::Activation::start(self, agent, scope, &mut prepared, journal).await?;
        let Prepared {
            model,
            specs,
            contract,
            ..
        } = prepared;

        if !agent.selected.is_empty() {
            state.clear();
        }
        let payload = payload::Payload(self);
        let mut menu = self.menu(
            specs,
            agent.strategy.is_none() && journal.checkpoint.is_none(),
        )?;
        let run = journal.id;
        let prior = if self.replay.is_some() && journal.checkpoint.is_none() {
            history
                .iter()
                .rposition(|t| matches!(t, Turn::User(_) | Turn::UserParts(_)))
                .unwrap_or(0)
        } else {
            0
        };
        let strategy = if agent.strategy.is_some() {
            "custom"
        } else {
            "tool_loop"
        };
        log::debug!(target: "toma::scheduler",
            "run={run} step={} event=schedule_started strategy={strategy} max_steps={} policies={} checkpoint={}",
            journal.step, def.max_steps, self.policies.len(), journal.checkpoint.is_some());
        let mut width = 0;
        let mut queued = std::collections::VecDeque::<ToolCall>::new();
        let mut seen = HashSet::new();
        if journal.checkpoint.is_some() {
            seen.extend(history.iter().filter_map(|turn| match turn {
                Turn::ToolResult { call_id, .. } => Some(call_id.clone()),
                _ => None,
            }));
        }
        while journal.step < def.max_steps {
            let step = journal.step + 1;
            if let Some(control) = journal.control {
                control.charge(scope)?;
                if let Some(task) = &control.stored {
                    task.charge(step).await?;
                    control.check_active(scope)?;
                }
            }
            journal.step = step;
            let action = agent.strategy().decide(history).inspect_err(|err| {
                let (level, code) = diagnostics::failure(err);
                log::log!(target: "toma::scheduler", level,
                    "run={run} step={step} event=decision_failed strategy={strategy} code={code}");
            })?;
            log::debug!(target: "toma::scheduler",
                "run={run} step={step} event=decision strategy={strategy} trigger={} action={:?} remaining={} queued={}",
                diagnostics::trigger(history), action.kind(), def.max_steps - step, queued.len());
            journal.record(EventKind::Proposed(action.kind()));
            if !self.policies.iter().all(|p| p.allows(scope, &action)) {
                log::warn!(
                    target: "toma::policy",
                    "run={} step={} event=policy_denied action={:?}",
                    journal.id, journal.step, action.kind(),
                );
                return Err(Error::Denied);
            }
            journal.check_wait(cancel, deadline)?;
            log::trace!(target: "toma::scheduler",
                "run={run} step={step} event=admitted action={:?} policies={}", action.kind(), self.policies.len());
            match action {
                Action::CallModel => {
                    let regular = if agent.strategy().offer_model_tools() {
                        menu.visible.as_slice()
                    } else {
                        &[]
                    };
                    self.check_offers(scope, regular)?;
                    menu.check_history(self, scope, history, &skills)?;
                    self.authorize_replay(scope, &history[..prior])?;
                    if model.provider.uses_continuation()
                        && (journal.checkpoint.is_some() || agent.strategy.is_some())
                    {
                        return Err(Error::UnsupportedModel);
                    }
                    if !model.provider.accepts_parts()
                        && history.iter().any(|t| matches!(t, Turn::UserParts(_)))
                    {
                        return Err(Error::UnsupportedModel);
                    }
                    let combined;
                    let offered = if skills.tools.is_empty() {
                        regular
                    } else {
                        combined = regular
                            .iter()
                            .chain(&skills.tools)
                            .cloned()
                            .collect::<Vec<_>>();
                        &combined
                    };
                    let (request, reservation) = model.request(
                        def,
                        scope,
                        &skills.instructions,
                        offered,
                        history,
                        journal,
                    )?;
                    log::debug!(
                        target: "toma::model",
                        "run={} step={step} event=model_request turns={} tools={} streaming={}",
                        journal.id, request.history.len(), offered.len(), journal.previews.is_some(),
                    );
                    if log::log_enabled!(target: "toma::tool", log::Level::Trace) {
                        for (index, spec) in offered.iter().take(32).enumerate() {
                            log::trace!(target: "toma::tool",
                                "run={run} step={step} event=tool_offered index={} tool={} source={}",
                                index + 1, payload.label(&spec.name),
                                if index < regular.len() { "agent" } else { "skill" });
                        }
                        if offered.len() > 32 {
                            log::trace!(target: "toma::tool",
                                "run={run} step={step} event=offers_omitted count={}", offered.len()-32);
                        }
                    }
                    payload.prompt(journal, &request);
                    self.before_dispatch(scope, journal, cancel, deadline, || Action::CallModel)?;
                    if let Some(reservation) = reservation {
                        let quoted = reservation.output_cap();
                        if journal
                            .checkpoint
                            .is_some_and(|state| state.output_cap != Some(quoted))
                            || model.provider.max_output_tokens().map(|v| v.get()) != Some(quoted)
                        {
                            return Err(Error::UnsupportedModel);
                        }
                        self.check_offers(scope, regular)?;
                        menu.check_history(self, scope, history, &skills)?;
                        self.authorize_replay(scope, &history[..prior])?;
                        journal.check_wait(cancel, deadline)?;
                        let event = reservation.commit(&mut journal.remaining).await?;
                        journal.record(event);
                        if let Some(task) = journal.control.and_then(|c| c.stored.as_ref()) {
                            task.check().await?;
                        }
                        // A reservation is never a license to bypass a late cancellation.
                        self.before_dispatch(scope, journal, cancel, deadline, || {
                            Action::CallModel
                        })?;
                        if model.provider.max_output_tokens().map(|v| v.get()) != Some(quoted) {
                            return Err(Error::UnsupportedModel);
                        }
                    }
                    let redact = journal.previews.is_some()
                        && (contract.is_some()
                            || skills.restricted()
                            || !self.policies.is_empty()
                            || !agent.strategy().allow_text_previews());
                    // Host callbacks and asynchronous reservations can invalidate the offer.
                    self.check_offers(scope, regular)?;
                    menu.check_history(self, scope, history, &skills)?;
                    self.authorize_replay(scope, &history[..prior])?;
                    journal.check_wait(cancel, deadline)?;
                    // Never reintroduce a pair removed by a context window.
                    if request.history.len() != history.len()
                        && matches!(history.last(), Some(Turn::User(_) | Turn::UserParts(_)))
                    {
                        state.clear();
                    }
                    state.take_usage();
                    let sent = std::time::Instant::now();
                    let reply = match journal.previews {
                        Some(tx) => {
                            stream::collect(
                                model.provider.as_ref(),
                                request,
                                state,
                                tx,
                                journal.id,
                                journal.step,
                                redact,
                            )
                            .await?
                        }
                        None => model.provider.generate_in(request, state).await?,
                    };
                    let count = match &reply {
                        ModelTurn::Single(Reply::Call(_)) => 1,
                        ModelTurn::Single(Reply::Final(_)) => 0,
                        ModelTurn::Batch(calls) => calls.len(),
                    };
                    log::debug!(
                        target: "toma::model",
                        "run={} step={step} event=model_response calls={count} elapsed_ms={}",
                        journal.id, sent.elapsed().as_millis(),
                    );
                    if model
                        .profile
                        .as_ref()
                        .is_some_and(|p| count > p.max_calls())
                    {
                        return Err(Error::UnsupportedModel);
                    }
                    match reply {
                        ModelTurn::Single(reply) => history.push(Turn::Assistant(reply)),
                        ModelTurn::Batch(calls) => {
                            // Check the entire envelope before any effect. Each call still
                            // goes through the normal step, policy and dispatch path below.
                            if journal.checkpoint.is_some() || agent.strategy.is_some() {
                                return Err(Error::UnsupportedModel);
                            }
                            if !(2..=32).contains(&calls.len()) {
                                return Err(Error::Protocol);
                            }
                            if def.max_steps - step < calls.len() as u32 + 2 {
                                return Err(Error::StepLimit);
                            }
                            let mut ids = HashSet::new();
                            for call in &calls {
                                if call.id.trim().is_empty()
                                    || seen.contains(&call.id)
                                    || !ids.insert(&call.id)
                                    || !call.arguments.is_object()
                                {
                                    return Err(Error::Protocol);
                                }
                                if !offered.iter().any(|spec| spec.name == call.name) {
                                    return Err(Error::Denied);
                                }
                                if skills.offers(&call.name)
                                    || matches!(
                                        self.tools.get(&call.name).map(|e| &e.binding),
                                        Some(Binding::Search(_) | Binding::Plan(_))
                                    )
                                {
                                    return Err(Error::UnsupportedModel);
                                }
                                self.check_tool_binding(scope, &call.name)?;
                            }
                            let reason;
                            (width, reason) = self.read_width(&calls, journal);
                            log::debug!(target: "toma::scheduler",
                                "run={run} step={step} event=batch_scheduled calls={} parallelism={} reason={reason}",
                                calls.len(), width.max(1).min(calls.len()));
                            log::debug!(
                                target: "toma::tool",
                                "run={} step={step} event=tool_batch calls={} parallelism={}",
                                journal.id, calls.len(), width.max(1).min(calls.len()),
                            );
                            queued = calls.into();
                            history.push(Turn::Assistant(Reply::Call(
                                queued.pop_front().ok_or(Error::Protocol)?,
                            )));
                        }
                    }
                    if let Some(u) = state.take_usage() {
                        journal.record(EventKind::TokensReported(u));
                    }
                    journal.record(EventKind::ModelFinished);
                }
                Action::RequestWrite { .. } => return Err(Error::Denied),
                Action::CallTool(call) => {
                    let internal = skills.offers(&call.name);
                    if !internal && !menu.visible.iter().any(|s| s.name == call.name) {
                        log::warn!(target: "toma::tool",
                            "run={run} step={step} event=tool_rejected reason=not_offered");
                        return Err(Error::Denied);
                    }
                    if call.id.trim().is_empty() || !seen.insert(call.id.clone()) {
                        log::warn!(target: "toma::tool",
                            "run={run} step={step} event=tool_rejected reason=invalid_or_duplicate_id");
                        return Err(Error::Protocol);
                    }
                    match history.last() {
                        Some(Turn::Assistant(Reply::Call(expected))) if expected != &call => {
                            return Err(Error::Protocol);
                        }
                        Some(Turn::Assistant(Reply::Call(_))) => {}
                        _ => history.push(Turn::Assistant(Reply::Call(call.clone()))),
                    }
                    skills.check()?;
                    if width > 1 && !queued.is_empty() {
                        let mut group = vec![call];
                        for next in queued.drain(..(width - 1).min(queued.len())) {
                            if !seen.insert(next.id.clone()) {
                                return Err(Error::Protocol);
                            }
                            group.push(next);
                        }
                        log::debug!(target: "toma::scheduler",
                            "run={run} step={step} event=group_started count={} queued={}", group.len(), queued.len());
                        // Retain all in-flight proposals on cancellation. No partial
                        // group can reach another decision or a model request.
                        let first_end = history.len();
                        history.extend(
                            group
                                .iter()
                                .skip(1)
                                .cloned()
                                .map(|c| Turn::Assistant(Reply::Call(c))),
                        );
                        let outputs = self
                            .read_group(scope, journal, cancel, deadline, &group, &skills)
                            .await.inspect_err(|err| {
                                let (level, code) = diagnostics::failure(err);
                                log::log!(target: "toma::scheduler", level,
                                    "run={run} step={step} event=group_aborted code={code} committed=0");
                            })?;
                        history.truncate(first_end);
                        log::debug!(target: "toma::scheduler",
                            "run={run} step={step} event=group_joined count={} order=proposal", outputs.len());
                        for (index, (call, output)) in group.into_iter().zip(outputs).enumerate() {
                            payload.result(journal, step + index as u32, Some(&call.name), &output);
                            let call_id = call.id.clone();
                            if index != 0 {
                                history.push(Turn::Assistant(Reply::Call(call)));
                            }
                            history.push(Turn::ToolResult { call_id, output });
                        }
                        if let Some(next) = queued.pop_front() {
                            history.push(Turn::Assistant(Reply::Call(next)));
                        }
                        tokio::task::yield_now().await;
                        continue;
                    }
                    let route = if internal {
                        "skill"
                    } else {
                        self.tools
                            .get(&call.name)
                            .ok_or(Error::Denied)?
                            .binding
                            .route()
                    };
                    let trace = diagnostics::ToolTrace::start(self, run, step, &call.name, route);
                    payload.call(journal, step, &call);
                    let name = call.name.clone();
                    let call_id = call.id.clone();
                    journal.record(EventKind::ToolStarted { name: name.clone() });
                    let result = async {
                        if let Some(task) = journal.control.and_then(|c| c.stored.as_ref()) {
                            task.check().await?;
                        }
                        self.before_dispatch(scope, journal, cancel, deadline, || {
                            Action::CallTool(call.clone())
                        })?;
                        let output = if internal {
                            let prior = skills.instructions.len();
                            let result = skills.dispatch(call, journal, cancel, deadline).await?;
                            if prior != skills.instructions.len()
                                && model.provider.continuation_binds_instructions()
                            {
                                state.clear();
                            }
                            result
                        } else {
                            skills.check()?;
                            let entry = self.tools.get(&name).ok_or(Error::Denied)?;
                            match &entry.binding {
                                Binding::Script(_) => return Err(Error::Denied),
                                Binding::Native(tool) => {
                                    tool.check_binding(scope)?;
                                    journal.check_wait(cancel, deadline)?;
                                    entry.bound(tool.call(scope, call.arguments).await?)?
                                }
                                Binding::Isolated(tool) => tool.execute(call).await?,
                                Binding::Plan(sink) => {
                                    plan::publish(scope, journal, sink.as_ref(), call.arguments)?
                                }
                                Binding::Search(limit) => {
                                    menu.search(self, scope, call.arguments, *limit, journal)?
                                }
                            }
                        };
                        Ok(output)
                    }
                    .await;
                    let output = trace.finish(result)?;
                    payload.result(journal, step, Some(&name), &output);
                    history.push(Turn::ToolResult { call_id, output });
                    journal.record(EventKind::ToolFinished { name });
                    if let Some(next) = queued.pop_front() {
                        history.push(Turn::Assistant(Reply::Call(next)));
                    }
                }
                Action::Complete(value) => {
                    let validated = output::validate(contract, scope, value)?;
                    self.before_dispatch(scope, journal, cancel, deadline, || {
                        Action::Complete(validated.clone())
                    })?;
                    skills.check()?;
                    if !approval {
                        payload.result(journal, step, None, &validated);
                    }
                    // Opaque provider handles may contain tool data and transient instructions.
                    if skills.restricted() || !agent.selected.is_empty() {
                        state.clear();
                    }
                    log::debug!(target: "toma::scheduler",
                        "run={run} step={step} event=output_validated awaiting_approval={approval}");
                    return Ok(if approval {
                        Progress::AwaitingApproval(validated)
                    } else {
                        Progress::Complete(validated)
                    });
                }
            }
            if journal.checkpoint.is_some() {
                log::debug!(target: "toma::scheduler", "run={run} step={step} event=checkpoint_yield");
                return Ok(Progress::Yield(history.pop().ok_or(Error::Protocol)?));
            }
            tokio::task::yield_now().await;
        }
        log::warn!(target: "toma::scheduler",
            "run={run} step={} event=steps_exhausted limit={}", journal.step, def.max_steps);
        Err(Error::StepLimit)
    }
}

/// A bounded, host-owned conversation with independent chat and execution views.
pub struct Session<'a> {
    runtime: &'a Runtime,
    agent: &'a Agent,
    scope: Scope,
    history: history::History,
    state: ModelState,
    max_pairs: usize,
    auto_compact: Option<conversation::AutoCompact>,
}
impl Runtime {
    pub fn session<'a>(
        &'a self,
        agent: &'a Agent,
        scope: Scope,
        max_pairs: usize,
    ) -> Result<Session<'a>> {
        if !(1..=1024).contains(&max_pairs) {
            return Err(Error::Config("invalid history window".into()));
        }
        Ok(Session {
            runtime: self,
            agent,
            scope,
            history: history::History::default(),
            auto_compact: None,
            state: ModelState::default(),
            max_pairs,
        })
    }
}
impl Session<'_> {
    pub fn clear(&mut self) {
        self.state.clear();
        self.history = history::History::default();
    }
    pub async fn send(&mut self, input: &str) -> RunReport {
        self.send_inner(input, &Cancellation::default(), None, None)
            .await
    }
    pub async fn send_stream(
        &mut self,
        input: &str,
        cancel: &Cancellation,
        previews: Sender<Preview>,
    ) -> RunReport {
        self.send_inner(input, cancel, Some(&previews), None).await
    }
    async fn send_inner(
        &mut self,
        input: &str,
        cancel: &Cancellation,
        previews: Option<&Sender<Preview>>,
        control: Option<&instance::Control<'_>>,
    ) -> RunReport {
        self.send_turn(
            self.agent,
            Turn::User(input.into()),
            cancel,
            previews,
            control,
        )
        .await
    }
    pub async fn send_parts(&mut self, parts: Vec<ContentPart>) -> RunReport {
        self.send_turn(
            self.agent,
            Turn::UserParts(parts),
            &Cancellation::default(),
            None,
            None,
        )
        .await
    }
    pub async fn send_parts_stream(
        &mut self,
        parts: Vec<ContentPart>,
        cancel: &Cancellation,
        previews: Sender<Preview>,
    ) -> RunReport {
        self.send_turn(
            self.agent,
            Turn::UserParts(parts),
            cancel,
            Some(&previews),
            None,
        )
        .await
    }
    /// Explicit selections apply to this exchange only.
    pub async fn send_with_skills(&mut self, input: &str, selected: &[&str]) -> RunReport {
        self.send_turn(
            &self.agent.select(selected),
            Turn::User(input.into()),
            &Cancellation::default(),
            None,
            None,
        )
        .await
    }
    async fn send_turn(
        &mut self,
        agent: &Agent,
        user: Turn,
        cancel: &Cancellation,
        previews: Option<&Sender<Preview>>,
        control: Option<&instance::Control<'_>>,
    ) -> RunReport {
        if self.history.restrict(self.runtime, &self.scope) {
            self.state.clear();
        }
        let mut staged = self.state.clone();
        let mut pending = self.history.begin(user, self.max_pairs);
        let report = self
            .runtime
            .run_exchange(
                agent,
                &self.scope,
                (pending.turns(), &mut staged),
                cancel,
                previews,
                control,
            )
            .await;
        match &report.output {
            Ok(value) => {
                let replay = self.runtime.supports_replay(agent);
                if pending.commit(value, replay, self.runtime, &self.scope) {
                    // Hidden outputs must not survive in an opaque provider cursor.
                    staged.clear();
                }
                self.state = staged;
                self.maintain_window();
            }
            Err(error) => pending.fail(report.status, error.clone()),
        }
        report
    }
}

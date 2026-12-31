//! In-memory, capability-limited instances of immutable host-registered agents.
mod batch;
mod discovery;
mod durable;
mod outbox;
pub use outbox::{FlushItem, FlushReport, StagedEvent, StagedPage};
mod resumable;
pub use resumable::{LoopApproval, LoopReport, WorkflowApproval, WorkflowReport};
mod team;
pub use team::{DelegatedResult, StoredTeam, TaskStatus, Team};
mod template;
mod worker;
mod write;
use super::{Agent, AgentDefinition, Cancellation, Preview, Runtime, Session};
pub use batch::{BatchDelivery, BatchItem, BatchReport};
pub use discovery::{InstanceCursor, QueuedEvent, QueuedPage};
pub use durable::WakeReport;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{sync::mpsc::Sender, time::Instant};
use toma_core::{Error, Result, RunReport, Scope};
pub use worker::EventWorker;

pub use toma_storage::TemplateId;

type Authorizer = dyn Fn(&Scope, Option<&TemplateId>) -> bool + Send + Sync;

/// A template owns its immutable definition. The host must explicitly authorize both
/// top-level use (no parent) and delegated use (a pinned parent identity).
pub struct AgentTemplate {
    id: TemplateId,
    agent: Agent,
    allowed: Arc<Authorizer>,
    children: HashSet<TemplateId>,
    workflow: Option<Arc<toma_workflow::Workflow>>,
}

impl AgentTemplate {
    pub fn new(
        agent: Agent,
        version: &str,
        allowed: impl Fn(&Scope, Option<&TemplateId>) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        let id = TemplateId::new(&agent.definition.name, version)?;
        Ok(Self {
            id,
            agent,
            allowed: Arc::new(allowed),
            children: HashSet::new(),
            workflow: None,
        })
    }
    pub fn allow_child(mut self, name: &str, version: &str) -> Result<Self> {
        let child = TemplateId::new(name, version)?;
        if name == self.id.name || !self.children.insert(child) {
            return Err(Error::Config(
                "recursive or duplicate child template".into(),
            ));
        }
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct InstanceLimits {
    pub max_live_per_tenant: usize,
    /// Root depth is zero. A limit of zero disables delegation.
    pub max_depth: u8,
    pub max_pairs: usize,
    pub tree_steps: u32,
    pub lifetime: Duration,
}

/// Optional host-wide admission, in addition to the per-pool limit.
/// Implementations must not wait for capacity. The returned guard owns one
/// slot until dropped. The tenant comes from the authorized instance scope.
pub trait InstanceQuota: Send + Sync {
    fn try_acquire(&self, tenant: &str) -> Result<Box<dyn Send + Sync>>;
}

pub struct InstancePool<'a> {
    persist_tools: bool,
    runtime: &'a Runtime,
    limits: InstanceLimits,
    templates: HashMap<TemplateId, AgentTemplate>,
    live: Mutex<HashMap<String, usize>>,
    quota: Option<Box<dyn InstanceQuota>>,
    next: AtomicU64,
}

struct Tree {
    remaining: AtomicU32,
    deadline: Instant,
    cancel: Cancellation,
}

pub(super) struct Control<'a> {
    tree: Arc<Tree>,
    lineage: Vec<&'a AgentTemplate>,
    task: Option<toma_coordination::TaskSignal>,
    pub(super) stored: Option<team::StoredTask>,
    access: Option<&'a (dyn Fn() -> bool + Send + Sync)>,
}

impl Runtime {
    /// Run a single turn with a live, request-specific host grant. Like
    /// AgentInstance::send_authorized, this can only further restrict access.
    /// The callback must be fast and nonblocking. Recheck at transport delivery.
    pub async fn run_authorized(
        &self,
        agent: &Agent,
        scope: &Scope,
        input: &str,
        allowed: impl Fn() -> bool + Send + Sync,
    ) -> RunReport {
        let control = Control {
            tree: Arc::new(Tree {
                remaining: AtomicU32::new(agent.definition.max_steps),
                deadline: Instant::now() + Duration::from_millis(agent.definition.timeout_ms),
                cancel: Cancellation::default(),
            }),
            lineage: Vec::new(),
            task: None,
            stored: None,
            access: Some(&allowed),
        };
        self.run_history(
            agent,
            scope,
            vec![toma_core::Turn::User(input.into())],
            &control.tree.cancel,
            None,
            Some(&control),
        )
        .await
    }
}

impl Control<'_> {
    /// Revalidate an already charged action without reserving a second step.
    pub(super) fn check_active(&self, scope: &Scope) -> Result<()> {
        self.check_time_and_cancellation()?;
        let mut parent = None;
        for template in &self.lineage {
            if !(template.allowed)(scope, parent) {
                return Err(Error::Denied);
            }
            parent = Some(&template.id);
        }
        if self.access.is_some_and(|allowed| !allowed()) {
            return Err(Error::Denied);
        }
        self.check_time_and_cancellation()
    }
    fn check_time_and_cancellation(&self) -> Result<()> {
        self.check_task()?;
        if self.tree.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= self.tree.deadline {
            return Err(Error::Timeout);
        }
        Ok(())
    }
    fn check(&self, scope: &Scope) -> Result<()> {
        self.check_active(scope)?;
        if self.tree.remaining.load(Ordering::Relaxed) == 0 {
            return Err(Error::StepLimit);
        }
        Ok(())
    }
    pub(super) fn charge(&self, scope: &Scope) -> Result<()> {
        self.check(scope)?;
        self.tree
            .remaining
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
            .map_err(|_| Error::StepLimit)?;
        Ok(())
    }
    pub(super) fn deadline(&self) -> Instant {
        self.task
            .as_ref()
            .map_or(self.tree.deadline, |t| self.tree.deadline.min(t.deadline()))
    }
    pub(super) fn check_task(&self) -> Result<()> {
        self.task.as_ref().map_or(Ok(()), |task| task.check())
    }
    pub(super) async fn task_stopped(&self) -> Error {
        let Some(task) = &self.task else {
            return std::future::pending().await;
        };
        if let Some(stored) = &self.stored {
            tokio::select! {
                biased;
                _=task.cancelled()=>Error::Cancelled,
                error=stored.watch()=>error,
            }
        } else {
            task.cancelled().await;
            Error::Cancelled
        }
    }
}

fn subset(child: &AgentDefinition, parent: &AgentDefinition) -> bool {
    child.model == parent.model
        && child.max_steps <= parent.max_steps
        && child.timeout_ms <= parent.timeout_ms
        && (parent.output.is_none() || parent.output == child.output)
        && child.tools.iter().all(|n| parent.tools.contains(n))
        && child
            .isolated_tools
            .iter()
            .all(|n| parent.isolated_tools.contains(n))
        && child
            .write_tools
            .iter()
            .all(|n| parent.write_tools.contains(n))
        && child.skills.iter().all(|n| parent.skills.contains(n))
        && child
            .available_skills
            .iter()
            .all(|n| parent.available_skills.contains(n))
        && child
            .explicit_skills
            .iter()
            .all(|n| parent.explicit_skills.contains(n))
        && child
            .skill_resources
            .iter()
            .all(|n| parent.skill_resources.contains(n))
        && parent
            .max_context_bytes
            .is_none_or(|limit| child.max_context_bytes.is_some_and(|v| v <= limit))
        && parent.token_budget.is_none_or(|budget| {
            child.token_budget.is_some_and(|v| {
                v.window <= budget.window && v.reserve_output >= budget.reserve_output
            })
        })
        && parent.run_budget.is_none_or(|budget| {
            child
                .run_budget
                .is_some_and(|v| v.tokens <= budget.tokens && v.cost_units <= budget.cost_units)
        })
}

impl<'r> InstancePool<'r> {
    pub fn new(runtime: &'r Runtime, limits: InstanceLimits) -> Result<Self> {
        if limits.max_live_per_tenant == 0
            || limits.max_depth > 32
            || !(1..=1024).contains(&limits.max_pairs)
            || limits.tree_steps == 0
            || limits.lifetime.is_zero()
            || Instant::now().checked_add(limits.lifetime).is_none()
        {
            return Err(Error::Config("invalid instance limits".into()));
        }
        Ok(Self {
            persist_tools: false,
            runtime,
            limits,
            templates: HashMap::new(),
            live: Mutex::new(HashMap::new()),
            quota: None,
            next: AtomicU64::new(1),
        })
    }
    /// Allow storing replay-authorized ordinary tool results in sleeping instances.
    /// Use only with a trusted store approved for the same data as the session.
    pub fn persist_tool_history(mut self) -> Result<Self> {
        if self.runtime.replay.is_none() || self.persist_tools {
            return Err(Error::Config(
                "tool persistence requires a replay policy".into(),
            ));
        }
        self.persist_tools = true;
        Ok(self)
    }

    /// Install before first use. Previously issued handles cannot be
    /// retroactively counted by a shared quota.
    pub fn shared_quota(mut self, quota: impl InstanceQuota + 'static) -> Result<Self> {
        if self.quota.is_some() || self.next.load(Ordering::Relaxed) != 1 {
            return Err(Error::Config(
                "quota must be installed once before use".into(),
            ));
        }
        self.quota = Some(Box::new(quota));
        Ok(self)
    }

    pub fn register(mut self, template: AgentTemplate) -> Result<Self> {
        if self
            .templates
            .insert(template.id.clone(), template)
            .is_some()
        {
            return Err(Error::Config("duplicate template".into()));
        }
        Ok(self)
    }
    pub fn spawn(&self, scope: Scope, name: &str, version: &str) -> Result<AgentInstance<'_>> {
        if [&scope.tenant, &scope.subject, &scope.session]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            return Err(Error::Denied);
        }
        let tree = Arc::new(Tree {
            remaining: AtomicU32::new(self.limits.tree_steps),
            deadline: Instant::now()
                .checked_add(self.limits.lifetime)
                .ok_or(Error::Timeout)?,
            cancel: Cancellation::default(),
        });
        self.create(
            scope,
            TemplateId::new(name, version)?,
            Control {
                tree,
                lineage: Vec::new(),
                task: None,
                stored: None,
                access: None,
            },
        )
    }

    fn create<'a>(
        &'a self,
        scope: Scope,
        id: TemplateId,
        mut control: Control<'a>,
    ) -> Result<AgentInstance<'a>> {
        let template = self.templates.get(&id).ok_or(Error::Denied)?;
        if let Some(parent) = control.lineage.last()
            && (control.lineage.len() > usize::from(self.limits.max_depth)
                || !parent.children.contains(&id)
                || control.lineage.iter().any(|t| t.id.name == id.name)
                || !subset(&template.agent.definition, &parent.agent.definition))
        {
            return Err(Error::Denied);
        }
        control.lineage.push(template);
        control.check(&scope)?;
        let session = self
            .runtime
            .session(&template.agent, scope, self.limits.max_pairs)?;
        // No host callback runs under the local counter lock. Release the guard
        // on any later failure, including a simultaneous local admission.
        let permit = if let Some(quota) = &self.quota {
            let permit = quota.try_acquire(&session.scope.tenant)?;
            control.check(&session.scope)?;
            Some(permit)
        } else {
            None
        };
        let mut live = self.live.lock().map_err(|_| Error::Unavailable)?;
        let count = live.entry(session.scope.tenant.clone()).or_default();
        if *count >= self.limits.max_live_per_tenant {
            return Err(Error::Full);
        }
        let id = self
            .next
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Error::Full)?;
        *count += 1;
        Ok(AgentInstance {
            pool: self,
            session,
            control,
            _permit: permit,
            id,
        })
    }
}

/// An in-memory handle with private history. Children borrow the parent and never
/// receive its messages, only the host scope, shared limits and cancellation signal.
pub struct AgentInstance<'a> {
    pool: &'a InstancePool<'a>,
    session: Session<'a>,
    control: Control<'a>,
    _permit: Option<Box<dyn Send + Sync>>,
    id: u64,
}

impl AgentInstance<'_> {
    fn check_tool_bindings(&self) -> Result<()> {
        self.session
            .agent
            .definition()
            .tools
            .iter()
            .try_for_each(|name| {
                self.pool
                    .runtime
                    .check_tool_binding(&self.session.scope, name)
            })
    }

    /// Unique only within the current pool. Do not use this value as a durable ID.
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn template(&self) -> &TemplateId {
        &self
            .control
            .lineage
            .last()
            .expect("instance has a template")
            .id
    }
    /// End this instance, release its host permit and revalidate its lineage
    /// before an adapter delivers a result. No new step is charged.
    pub fn finish_use(mut self) -> Result<()> {
        drop(self._permit.take());
        self.control.check_active(&self.session.scope)
    }
    pub fn remaining_steps(&self) -> u32 {
        self.control.tree.remaining.load(Ordering::Relaxed)
    }
    pub fn cancellation(&self) -> Cancellation {
        self.control.tree.cancel.clone()
    }
    pub fn child(&self, name: &str, version: &str) -> Result<AgentInstance<'_>> {
        self.pool.create(
            self.session.scope.clone(),
            TemplateId::new(name, version)?,
            Control {
                tree: self.control.tree.clone(),
                lineage: self.control.lineage.clone(),
                task: self.control.task.clone(),
                stored: self.control.stored.clone(),
                access: self.control.access,
            },
        )
    }
    /// Revalidate a request-specific host grant at the same action boundaries
    /// as the template lineage. The grant cannot expand template permissions.
    pub async fn send_authorized(
        &mut self,
        input: &str,
        allowed: impl Fn() -> bool + Send + Sync,
    ) -> RunReport {
        let control = Control {
            tree: self.control.tree.clone(),
            lineage: self.control.lineage.clone(),
            task: self.control.task.clone(),
            stored: self.control.stored.clone(),
            access: Some(&allowed),
        };
        self.session
            .send_inner(input, &control.tree.cancel, None, Some(&control))
            .await
    }
    pub async fn send(&mut self, input: &str) -> RunReport {
        self.session
            .send_inner(input, &self.control.tree.cancel, None, Some(&self.control))
            .await
    }
    /// Explicit selection does not bypass the instance's lineage or budget.
    pub async fn send_with_skills(&mut self, input: &str, selected: &[&str]) -> RunReport {
        self.session
            .send_turn(
                &self.session.agent.select(selected),
                toma_core::Turn::User(input.into()),
                &self.control.tree.cancel,
                None,
                Some(&self.control),
            )
            .await
    }
    pub async fn send_stream(&mut self, input: &str, previews: Sender<Preview>) -> RunReport {
        self.session
            .send_inner(
                input,
                &self.control.tree.cancel,
                Some(&previews),
                Some(&self.control),
            )
            .await
    }
    pub async fn run_once(mut self, input: &str) -> RunReport {
        self.send(input).await
    }
}

impl Drop for AgentInstance<'_> {
    fn drop(&mut self) {
        if let Ok(mut live) = self.pool.live.lock() {
            let tenant = &self.session.scope.tenant;
            if let Some(count) = live.get_mut(tenant) {
                *count -= 1;
                if *count == 0 {
                    live.remove(tenant);
                }
            }
        }
    }
}

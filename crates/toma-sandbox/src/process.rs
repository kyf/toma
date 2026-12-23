//! Lifecycle contract for host-provided, preconfigured isolated workloads.
//! This supervisor never spawns host commands and cannot provide OS isolation on its own.
use async_trait::async_trait;
use std::{future::Future, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    runtime::Handle,
    sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError, oneshot},
    time::{Instant, sleep_until, timeout},
};
use toma_core::{Error, Result};

/// All guarantees are mandatory. Only trusted host code may supply a backend.
#[derive(Clone, Copy, Default, Debug)]
pub struct ProcessIsolation {
    pub private_filesystem: bool,
    pub no_network: bool,
    pub no_host_secrets: bool,
    pub unprivileged: bool,
    pub resource_limits: bool,
    pub process_tree_cleanup: bool,
}

impl ProcessIsolation {
    fn require_all(self) -> Result<()> {
        if self.private_filesystem
            && self.no_network
            && self.no_host_secrets
            && self.unprivileged
            && self.resource_limits
            && self.process_tree_cleanup
        {
            Ok(())
        } else {
            Err(Error::Sandbox)
        }
    }
}

/// The host backend enforces these limits even after the caller disappears.
/// CPU, memory, number of processes and output (including stderr) apply to the whole tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessLimits {
    pub wall_time: Duration,
    pub cpu_time: Duration,
    pub memory_bytes: u64,
    pub max_processes: u32,
    pub output_bytes: u64,
    pub cleanup_time: Duration,
}

impl ProcessLimits {
    fn validate(self) -> Result<()> {
        if self.wall_time.is_zero()
            || self.wall_time > Duration::from_secs(86400)
            || self.cleanup_time.is_zero()
            || self.cleanup_time > Duration::from_secs(60)
            || self.cpu_time.is_zero()
            || self.memory_bytes == 0
            || self.max_processes == 0
            || self.output_bytes == 0
        {
            return Err(Error::Config("invalid isolated process limits".into()));
        }
        Ok(())
    }
}

/// The backend must drain stderr independently, without forwarding secrets to the model.
pub struct ProcessPipes {
    pub stdin: Box<dyn AsyncWrite + Send + Unpin>,
    pub stdout: Box<dyn AsyncRead + Send + Unpin>,
}

/// No model-supplied executable, arguments, path or environment may enter this interface.
pub trait ProcessBackend: Send + Sync {
    fn isolation(&self) -> ProcessIsolation;
    /// Allocate an unstarted job without blocking. Reject unenforceable limits.
    fn prepare(&self, limits: ProcessLimits) -> Result<Box<dyn ProcessJob>>;
}

/// Implementors must also stop on Drop and enforce independent, platform-level deadlines.
#[async_trait]
pub trait ProcessJob: Send {
    /// Startup may be cancelled at any await. Retain ownership of partially started resources.
    async fn start(&mut self) -> Result<ProcessPipes>;
    /// Idempotently request immediate tree termination. Must not block or panic.
    fn terminate(&mut self);
    /// Confirm tree exit and resource removal, including after a failed or cancelled startup.
    async fn reap(&mut self) -> Result<()>;
}

/// One active job per supervisor, shared across clones. Construct a new supervisor
/// only after resolving uncertain cleanup on the host.
#[derive(Clone)]
pub struct ProcessSupervisor {
    backend: Arc<dyn ProcessBackend>,
    limits: ProcessLimits,
    gate: Arc<Semaphore>,
}

struct Active {
    job: Box<dyn ProcessJob>,
    permit: OwnedSemaphorePermit,
    cleaned: bool,
}

impl Drop for Active {
    fn drop(&mut self) {
        if !self.cleaned {
            self.permit.semaphore().close();
            self.job.terminate();
        }
    }
}

impl ProcessSupervisor {
    pub fn new(backend: impl ProcessBackend + 'static, limits: ProcessLimits) -> Result<Self> {
        limits.validate()?;
        backend.isolation().require_all()?;
        Ok(Self {
            backend: Arc::new(backend),
            limits,
            gate: Arc::new(Semaphore::new(1)),
        })
    }

    pub fn limits(&self) -> ProcessLimits {
        self.limits
    }

    /// Run one exchange. Dropping the returned future signals cancellation to an
    /// independent owner that still terminates and reaps the job. Successful output
    /// is withheld until cleanup has been confirmed.
    pub async fn run<T, F, Fut>(&self, exchange: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(ProcessPipes) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        let runtime = Handle::try_current().map_err(|_| Error::Unavailable)?;
        let deadline = Instant::now() + self.limits.wall_time;
        let permit = self
            .gate
            .clone()
            .try_acquire_owned()
            .map_err(|err| match err {
                TryAcquireError::Closed => Error::Sandbox,
                TryAcquireError::NoPermits => Error::Full,
            })?;
        self.backend.isolation().require_all()?;
        let mut active = Active {
            job: self.backend.prepare(self.limits)?,
            permit,
            cleaned: false,
        };
        let cleanup = self.limits.cleanup_time;
        let output_bytes = self.limits.output_bytes;
        let (mut tx, rx) = oneshot::channel();
        runtime.spawn(async move {
            let result = match within(&mut tx, deadline, active.job.start()).await {
                Ok(mut pipes) => {
                    // Cap bytes visible to the caller even if the backend emits excess stdout.
                    // The backend still enforces aggregate output, including stderr.
                    pipes.stdout = Box::new(pipes.stdout.take(output_bytes));
                    within(&mut tx, deadline, async { exchange(pipes).await }).await
                }
                Err(error) => Err(error),
            };
            active.job.terminate();
            active.cleaned = matches!(timeout(cleanup, active.job.reap()).await, Ok(Ok(())));
            let result = if active.cleaned {
                result
            } else {
                Err(Error::Sandbox)
            };
            drop(active);
            let _ = tx.send(result);
        });
        rx.await.map_err(|_| Error::Sandbox)?
    }
}

async fn within<T, R>(
    tx: &mut oneshot::Sender<R>,
    deadline: Instant,
    future: impl Future<Output = Result<T>>,
) -> Result<T> {
    if Instant::now() >= deadline {
        return Err(Error::Timeout);
    }
    tokio::select! {
        biased;
        _ = tx.closed() => Err(Error::Cancelled),
        _ = sleep_until(deadline) => Err(Error::Timeout),
        out = future => if Instant::now() >= deadline { Err(Error::Timeout) } else { out },
    }
}

use async_trait::async_trait;
use std::{
    future::pending,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::Notify,
    time::{Instant, sleep, timeout},
};
use toma_core::{Error, Result};
use toma_sandbox::*;

const LIMITS: ProcessLimits = ProcessLimits {
    wall_time: Duration::from_secs(5),
    cpu_time: Duration::from_secs(1),
    cleanup_time: Duration::from_secs(2),
    memory_bytes: 64 << 20,
    max_processes: 1,
    output_bytes: 4096,
};

#[derive(Default)]
struct State {
    events: Mutex<Vec<&'static str>>,
    revoked: AtomicBool,
    started: Notify,
    cleaned: Notify,
}
impl State {
    fn push(&self, event: &'static str) {
        self.events.lock().unwrap().push(event);
    }
    fn events(&self) -> Vec<&'static str> {
        self.events.lock().unwrap().clone()
    }
}

#[derive(Clone)]
struct Mock(Arc<State>, &'static str);

impl ProcessBackend for Mock {
    fn isolation(&self) -> ProcessIsolation {
        ProcessIsolation {
            private_filesystem: self.1 != "filesystem",
            no_network: self.1 != "network" && !self.0.revoked.load(Ordering::SeqCst),
            no_host_secrets: self.1 != "secrets",
            unprivileged: self.1 != "user",
            resource_limits: self.1 != "resources",
            process_tree_cleanup: self.1 != "tree",
        }
    }
    fn prepare(&self, limits: ProcessLimits) -> Result<Box<dyn ProcessJob>> {
        assert_eq!(limits, LIMITS);
        self.0.push("prepare");
        if self.1 == "reject" {
            return Err(Error::Sandbox);
        }
        Ok(Box::new(self.clone()))
    }
}

#[async_trait]
impl ProcessJob for Mock {
    async fn start(&mut self) -> Result<ProcessPipes> {
        self.0.push("start");
        self.0.started.notify_one();
        match self.1 {
            "fail" => return Err(Error::Unavailable),
            "stall" => pending().await,
            "slow" => sleep(Duration::from_secs(4)).await,
            _ => {}
        }
        Ok(ProcessPipes {
            stdin: Box::new(tokio::io::sink()),
            stdout: Box::new(tokio::io::repeat(1)),
        })
    }
    fn terminate(&mut self) {
        self.0.push("terminate");
    }
    async fn reap(&mut self) -> Result<()> {
        self.0.push("reap");
        match self.1 {
            "timeout" => pending().await,
            "leaked" => return Err(Error::Sandbox),
            _ => {}
        }
        tokio::task::yield_now().await;
        self.0.push("clean");
        self.0.cleaned.notify_one();
        Ok(())
    }
}

fn setup(mode: &'static str) -> (ProcessSupervisor, Arc<State>) {
    let state = Arc::new(State::default());
    let supervisor = ProcessSupervisor::new(Mock(state.clone(), mode), LIMITS).unwrap();
    (supervisor, state)
}

#[tokio::test]
async fn missing_isolation_or_invalid_limits_fail_before_startup() {
    for mode in [
        "filesystem",
        "network",
        "secrets",
        "user",
        "resources",
        "tree",
    ] {
        assert!(matches!(
            ProcessSupervisor::new(Mock(Arc::default(), mode), LIMITS),
            Err(Error::Sandbox)
        ));
    }
    for limits in [
        ProcessLimits {
            wall_time: Duration::MAX,
            ..LIMITS
        },
        ProcessLimits {
            cleanup_time: Duration::ZERO,
            ..LIMITS
        },
        ProcessLimits {
            cpu_time: Duration::ZERO,
            ..LIMITS
        },
        ProcessLimits {
            max_processes: 0,
            ..LIMITS
        },
        ProcessLimits {
            memory_bytes: 0,
            ..LIMITS
        },
        ProcessLimits {
            output_bytes: 0,
            ..LIMITS
        },
    ] {
        assert!(ProcessSupervisor::new(Mock(Arc::default(), "ok"), limits).is_err());
    }
    let (supervisor, state) = setup("ok");
    state.revoked.store(true, Ordering::SeqCst);
    assert_eq!(
        supervisor.run(|_| async { Ok(1) }).await,
        Err(Error::Sandbox)
    );
    assert!(state.events().is_empty());
    let (supervisor, state) = setup("reject");
    assert_eq!(
        supervisor.run(|_| async { Ok(1) }).await,
        Err(Error::Sandbox)
    );
    assert_eq!(state.events(), ["prepare"]);
}

#[tokio::test]
async fn result_waits_for_cleanup_on_success_error_and_partial_start() {
    for mode in ["ok", "error", "fail"] {
        let (supervisor, state) = setup(mode);
        let result = supervisor
            .run(move |_| async move {
                assert_ne!(mode, "fail");
                if mode == "error" {
                    Err(Error::Tool)
                } else {
                    Ok(7)
                }
            })
            .await;
        assert_eq!(
            result,
            match mode {
                "error" => Err(Error::Tool),
                "fail" => Err(Error::Unavailable),
                _ => Ok(7),
            }
        );
        assert_eq!(
            state.events(),
            ["prepare", "start", "terminate", "reap", "clean"]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn deadline_includes_startup_and_interaction() {
    for mode in ["stall", "slow"] {
        let (supervisor, state) = setup(mode);
        let start = Instant::now();
        let result = supervisor
            .run(|_| async {
                sleep(Duration::from_secs(2)).await;
                Ok(1)
            })
            .await;
        assert_eq!(result, Err(Error::Timeout));
        assert_eq!(start.elapsed(), LIMITS.wall_time);
        assert_eq!(
            state.events(),
            ["prepare", "start", "terminate", "reap", "clean"]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn dropping_caller_during_start_or_exchange_still_reaps_and_returns_permit() {
    for mode in ["stall", "ok"] {
        let (supervisor, state) = setup(mode);
        let cloned = supervisor.clone();
        let request = tokio::spawn(async move { cloned.run(|_| pending::<Result<()>>()).await });
        state.started.notified().await;
        assert_eq!(supervisor.run(|_| async { Ok(1) }).await, Err(Error::Full));
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        timeout(Duration::from_secs(1), state.cleaned.notified())
            .await
            .unwrap();
        assert_eq!(
            state.events(),
            ["prepare", "start", "terminate", "reap", "clean"]
        );
        if mode == "ok" {
            assert_eq!(supervisor.run(|_| async { Ok(1) }).await, Ok(1));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn unconfirmed_cleanup_suppresses_success_and_disables_clones() {
    for mode in ["leaked", "timeout"] {
        let (supervisor, state) = setup(mode);
        let other = supervisor.clone();
        assert_eq!(
            supervisor.run(|_| async { Ok(7) }).await,
            Err(Error::Sandbox)
        );
        assert_eq!(other.run(|_| async { Ok(1) }).await, Err(Error::Sandbox));
        assert_eq!(
            state.events(),
            ["prepare", "start", "terminate", "reap", "terminate"]
        );
    }
}

#[tokio::test]
async fn stdout_delivered_to_host_is_capped() {
    let (supervisor, _) = setup("ok");
    let n = supervisor
        .run(|mut pipes| async move {
            Ok(tokio::io::copy(&mut pipes.stdout, &mut tokio::io::sink())
                .await
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(n, LIMITS.output_bytes);
}

//! Host-selected Linux Docker workloads. No arbitrary host commands or mounts.
//! See the image trust and resource requirements in the adapter README.
#![cfg(target_os = "linux")]

use async_trait::async_trait;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;
use toma_core::{Error, Result};
use toma_sandbox::{ProcessBackend, ProcessIsolation, ProcessJob, ProcessLimits, ProcessPipes};

/// Requires a trusted daemon and an audited local image containing GNU timeout
/// and /opt/toma/entry. Both the root filesystem and image config are trusted.
pub struct Docker {
    image: String,
}

fn valid_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

impl Docker {
    pub fn from_trusted_image(image: &str) -> Result<Self> {
        if !image.strip_prefix("sha256:").is_some_and(valid_id) {
            return Err(Error::Config(
                "expected immutable local Docker image ID".into(),
            ));
        }
        Ok(Self {
            image: image.into(),
        })
    }
}

impl ProcessBackend for Docker {
    fn isolation(&self) -> ProcessIsolation {
        ProcessIsolation {
            private_filesystem: true,
            no_network: true,
            no_host_secrets: true,
            unprivileged: true,
            resource_limits: true,
            process_tree_cleanup: true,
        }
    }

    fn prepare(&self, limits: ProcessLimits) -> Result<Box<dyn ProcessJob>> {
        // Half a CPU plus a shorter wall deadline bounds aggregate CPU, including children.
        if limits.wall_time < Duration::from_secs(1)
            || limits.wall_time > Duration::from_secs(300)
            || limits.cpu_time < limits.wall_time
            || limits.memory_bytes < 32 * 1024 * 1024
            || limits.memory_bytes > 4 * 1024 * 1024 * 1024
            || !(2..=128).contains(&limits.max_processes)
            || !(1..=4 * 1024 * 1024).contains(&limits.output_bytes)
            || limits.cleanup_time < Duration::from_secs(5)
        {
            return Err(Error::Sandbox);
        }
        Ok(Box::new(Job {
            image: self.image.clone(),
            limits,
            stop: Arc::default(),
            finished: None,
        }))
    }
}

fn cli(seconds: u64) -> Command {
    let mut cmd = Command::new("/usr/bin/timeout");
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/nonexistent")
        .args([
            "--signal=KILL",
            &seconds.to_string(),
            "/usr/bin/docker",
            "--config",
            "/nonexistent",
            "--host",
            "unix:///var/run/docker.sock",
        ]);
    cmd
}

fn query(args: &[&str]) -> Result<String> {
    let operation = match args.first().copied() {
        Some("info") => "info",
        Some("image") => "image_inspect",
        Some("create") => "create",
        Some("rm") => "remove",
        Some("ps") => "verify_cleanup",
        _ => "other",
    };
    log::trace!(target: "toma::sandbox", "event=docker_query operation={operation}");
    let out = cli(4).args(args).output().map_err(|_| {
        log::error!(target: "toma::sandbox", "event=docker_spawn_failed operation={operation}");
        Error::Sandbox
    })?;
    if !out.status.success() {
        // A concurrent auto-remove can legitimately win this race.
        let level = if operation == "remove" {
            log::Level::Trace
        } else {
            log::Level::Error
        };
        log::log!(
            target: "toma::sandbox", level,
            "event=docker_query_failed operation={operation} status={:?}",
            out.status.code(),
        );
        return Err(Error::Sandbox);
    }
    Ok(String::from_utf8(out.stdout)
        .map_err(|_| Error::Sandbox)?
        .trim()
        .to_owned())
}

fn create(image: &str, l: ProcessLimits) -> Result<String> {
    let info: serde_json::Value =
        serde_json::from_str(&query(&["info", "--format", "{{json .}}"])?)
            .map_err(|_| Error::Sandbox)?;
    if info["OSType"] != "linux"
        || info["CgroupVersion"] != "2"
        || [
            "MemoryLimit",
            "SwapLimit",
            "PidsLimit",
            "CpuCfsQuota",
            "CpuCfsPeriod",
        ]
        .iter()
        .any(|k| info[*k] != true)
        || !info["SecurityOptions"].as_array().is_some_and(|a| {
            a.iter()
                .any(|v| v.as_str().is_some_and(|s| s.starts_with("name=seccomp")))
        })
    {
        log::error!(target: "toma::sandbox", "event=docker_isolation_unavailable");
        return Err(Error::Sandbox);
    }
    let volumes = query(&[
        "image",
        "inspect",
        "--format",
        "{{json .Config.Volumes}}",
        image,
    ])?;
    if !matches!(volumes.as_str(), "null" | "{}") {
        return Err(Error::Sandbox);
    }
    let id = query(&[
        "create",
        "--pull=never",
        "--rm",
        "-i",
        "--read-only",
        "--network=none",
        "--user=65534:65534",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--ipc=none",
        "--cgroupns=private",
        "--no-healthcheck",
        "--log-driver=none",
        "--label=toma.isolated=1",
        "--tmpfs=/tmp:rw,nosuid,nodev,noexec,size=16m,mode=1777",
        "--workdir=/tmp",
        "--ulimit=core=0:0",
        "--ulimit=nofile=128:128",
        "--memory",
        &l.memory_bytes.to_string(),
        "--memory-swap",
        &l.memory_bytes.to_string(),
        "--cpu-period=10000",
        "--cpu-quota=5000",
        "--pids-limit",
        &l.max_processes.to_string(),
        "--entrypoint=/usr/bin/timeout",
        image,
        "--signal=KILL",
        &l.wall_time.as_secs().to_string(),
        "/opt/toma/entry",
    ])?;
    if !valid_id(&id) {
        return Err(Error::Sandbox);
    }
    Ok(id)
}

struct Container(String);
impl Container {
    fn remove(&mut self) -> Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        // Auto-removal can race the explicit kill. An unavailable daemon is not evidence of cleanup.
        let _ = query(&["rm", "-f", "-v", &self.0]);
        for _ in 0..10 {
            if query(&[
                "ps",
                "-a",
                "-q",
                "--no-trunc",
                "--filter",
                &format!("id={}", self.0),
            ])?
            .is_empty()
            {
                self.0.clear();
                return Ok(());
            }
            thread::sleep(Duration::from_millis(50));
        }
        Err(Error::Sandbox)
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

struct Job {
    image: String,
    limits: ProcessLimits,
    stop: Arc<AtomicBool>,
    finished: Option<oneshot::Receiver<Result<()>>>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.terminate();
    }
}

type Attached = (std::process::ChildStdin, UnixStream);

#[async_trait]
impl ProcessJob for Job {
    async fn start(&mut self) -> Result<ProcessPipes> {
        if self.finished.is_some() || self.stop.load(Ordering::SeqCst) {
            return Err(Error::Sandbox);
        }
        let (ready, attached) = oneshot::channel();
        let (done, finished) = oneshot::channel();
        self.finished = Some(finished);
        let (image, limits, stop) = (self.image.clone(), self.limits, self.stop.clone());
        // Independent ownership survives a dropped exchange or a stopped Tokio runtime.
        thread::Builder::new()
            .name("toma-docker".into())
            .spawn(move || {
                let outcome = supervise(&image, limits, stop, ready);
                let _ = done.send(outcome);
            })
            .map_err(|_| Error::Sandbox)?;
        let (input, output) = attached.await.map_err(|_| Error::Sandbox)?;
        output.set_nonblocking(true).map_err(|_| Error::Sandbox)?;
        let stdin = tokio::net::unix::pipe::Sender::from_owned_fd(input.into())
            .map_err(|_| Error::Sandbox)?;
        let stdout = tokio::net::UnixStream::from_std(output).map_err(|_| Error::Sandbox)?;
        Ok(ProcessPipes {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
        })
    }
    fn terminate(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
    async fn reap(&mut self) -> Result<()> {
        match self.finished.take() {
            Some(done) => done.await.map_err(|_| Error::Sandbox)?,
            None => Ok(()),
        }
    }
}

struct Budget {
    remaining: AtomicU64,
    failed: AtomicBool,
}

impl Budget {
    fn pump(&self, mut from: impl Read, mut to: impl Write) {
        let mut buf = [0; 8192];
        while let Ok(n) = from.read(&mut buf) {
            if n == 0 {
                return;
            }
            if self
                .remaining
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(n as u64)
                })
                .is_err()
                || to.write_all(&buf[..n]).is_err()
            {
                break;
            }
        }
        self.failed.store(true, Ordering::SeqCst);
    }
}

fn supervise(
    image: &str,
    l: ProcessLimits,
    stop: Arc<AtomicBool>,
    ready: oneshot::Sender<Attached>,
) -> Result<()> {
    let deadline = Instant::now() + l.wall_time;
    log::debug!(
        target: "toma::sandbox",
        "event=docker_creating wall_seconds={} memory_bytes={} max_processes={}",
        l.wall_time.as_secs(), l.memory_bytes, l.max_processes,
    );
    let mut container = Container(
        create(image, l)
            .inspect_err(|_| log::error!(target: "toma::sandbox", "event=docker_create_failed"))?,
    );
    log::debug!(target: "toma::sandbox", "event=docker_created");
    if stop.load(Ordering::SeqCst) || Instant::now() >= deadline {
        return container.remove();
    }
    let (output, forward) = UnixStream::pair().map_err(|_| Error::Sandbox)?;
    forward
        .set_write_timeout(Some(Duration::from_secs(1)))
        .map_err(|_| Error::Sandbox)?;
    let mut child = cli(l.wall_time.as_secs() + 2)
        .args(["start", "-ai", &container.0])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| Error::Sandbox)?;
    let budget = Budget {
        remaining: AtomicU64::new(l.output_bytes),
        failed: AtomicBool::new(false),
    };
    let input = child.stdin.take().ok_or(Error::Sandbox)?;
    let out = child.stdout.take().ok_or(Error::Sandbox)?;
    let err = child.stderr.take().ok_or(Error::Sandbox)?;
    thread::scope(|scope| -> Result<()> {
        scope.spawn(|| budget.pump(out, forward));
        scope.spawn(|| budget.pump(err, std::io::sink()));
        log::debug!(target: "toma::sandbox", "event=docker_attached");
        let _ = ready.send((input, output));
        while !stop.load(Ordering::SeqCst)
            && !budget.failed.load(Ordering::SeqCst)
            && Instant::now() < deadline
        {
            if let Some(status) = child.try_wait().map_err(|_| Error::Sandbox)? {
                log::debug!(target: "toma::sandbox", "event=docker_exit status={:?}", status.code());
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let removed = container.remove();
        log::debug!(
            target: "toma::sandbox",
            "event=docker_cleanup verified={} pipe_failed={}",
            removed.is_ok(), budget.failed.load(Ordering::SeqCst),
        );
        let _ = child.kill();
        let _ = child.wait();
        removed
    })?;
    if budget.failed.load(Ordering::SeqCst) {
        return Err(Error::Sandbox);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_mutable_tag_flags_or_unsupported_limits() {
        for s in ["python:latest", "--privileged", "sha256:1", ""] {
            assert!(Docker::from_trusted_image(s).is_err());
        }
        let d = Docker::from_trusted_image(&format!("sha256:{}", "a".repeat(64))).unwrap();
        let mut l = ProcessLimits {
            wall_time: Duration::from_secs(10),
            cpu_time: Duration::from_secs(10),
            memory_bytes: 67108864,
            max_processes: 8,
            output_bytes: 4096,
            cleanup_time: Duration::from_secs(10),
        };
        assert!(d.prepare(l).is_ok());
        l.cpu_time = Duration::from_secs(1);
        assert!(d.prepare(l).is_err());
    }
    #[test]
    fn stderr_and_stdout_share_one_limit() {
        let b = Budget {
            remaining: AtomicU64::new(4),
            failed: AtomicBool::new(false),
        };
        b.pump(&b"abc"[..], std::io::sink());
        let mut visible = vec![];
        b.pump(&b"de"[..], &mut visible);
        assert!(b.failed.load(Ordering::SeqCst));
        assert!(visible.is_empty());
    }
}

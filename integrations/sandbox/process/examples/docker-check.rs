#[cfg(target_os = "linux")]
#[tokio::main(flavor = "current_thread")]
async fn main() -> toma::Result<()> {
    toma::init_logging_from_env()?;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use toma::{Error, ProcessLimits, ProcessSupervisor};
    let image = std::env::var("TOMA_TEST_IMAGE").map_err(|_| Error::Sandbox)?;
    let make = || {
        ProcessSupervisor::new(
            toma_docker::Docker::from_trusted_image(&image)?,
            ProcessLimits {
                wall_time: Duration::from_secs(15),
                cpu_time: Duration::from_secs(15),
                memory_bytes: 268435456,
                max_processes: 16,
                output_bytes: 8192,
                cleanup_time: Duration::from_secs(12),
            },
        )
    };
    let sup = make()?;
    let probe = || {
        sup.run(|mut p| async move {
            p.stdin
                .write_all(b"{\"probe\":\"limits\"}\n")
                .await
                .map_err(|_| Error::Tool)?;
            let mut line = String::new();
            p.stdout
                .read_to_string(&mut line)
                .await
                .map_err(|_| Error::Tool)?;
            if line != "isolated\n" {
                // Only numeric fixture source locations cross the guest boundary.
                let location = line
                    .trim()
                    .strip_prefix("probe_failed=")
                    .and_then(|s| s.parse::<u32>().ok());
                log::error!(
                    target: "toma::sandbox",
                    "event=limits_probe_failed fixture_line={location:?} bytes={}",
                    line.len(),
                );
                return Err(Error::Sandbox);
            }
            Ok(())
        })
    };
    probe().await?;
    println!("docker isolation=ok python=ok node=ok");
    let task = sup.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let blocked = tokio::spawn(async move {
        task.run(|mut p| async move {
            p.stdin
                .write_all(b"{\"probe\":\"hold\"}\n")
                .await
                .map_err(|_| Error::Tool)?;
            let mut bytes = [0; 6];
            p.stdout
                .read_exact(&mut bytes)
                .await
                .map_err(|_| Error::Tool)?;
            assert_eq!(&bytes, b"ready\n");
            tx.send(()).map_err(|_| Error::Cancelled)?;
            std::future::pending::<toma::Result<()>>().await
        })
        .await
    });
    rx.await.map_err(|_| Error::Sandbox)?;
    blocked.abort();
    let _ = blocked.await;
    let start = tokio::time::Instant::now();
    loop {
        match probe().await {
            Err(Error::Full) if start.elapsed() < Duration::from_secs(12) => {
                tokio::time::sleep(Duration::from_millis(50)).await
            }
            other => {
                other?;
                break;
            }
        }
    }
    let overflow = make()?
        .run(|mut p| async move {
            p.stdin
                .write_all(b"{\"probe\":\"overflow\"}\n")
                .await
                .map_err(|_| Error::Tool)?;
            let mut bytes = vec![];
            p.stdout
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| Error::Tool)?;
            Ok(())
        })
        .await;
    assert_eq!(overflow, Err(Error::Sandbox));
    println!("docker cancellation=ok reused=ok stderr-limit=ok");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("requires Linux Docker")
}

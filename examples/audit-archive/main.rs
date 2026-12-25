use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use toma::{Agent, AuditContext, AuditKind, Error, RunStatus, Runtime, Scope};
use toma_mock::Echo;
use toma_storage_sqlite::SqliteAuditArchive;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("audit.db");
    let scope = Scope::new("demo", "operator", "session")?;
    let expected = scope.clone();
    let context = AuditContext::new(8, 11, 23, 42, 7)?;
    let deadline = 1000; // Simulated host clock, in milliseconds.
    let agent = Agent::builder("answer").build()?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let lost = Arc::new(AtomicBool::new(false));
    let flag = lost.clone();
    let rt = Runtime::new(Echo).audit(
        move |who, _| (who == &expected).then_some(context),
        move |record| {
            if tx.try_send(record).is_err() {
                flag.store(true, Ordering::Relaxed);
            }
        },
    );
    let execute = async move {
        let report = rt.run(&agent, &scope, "hello").await;
        drop(rt); // Close the sender so the writer can drain and finish.
        report
    };
    let persist = async {
        let archive = SqliteAuditArchive::open(&path).await?;
        while let Some(event) = rx.recv().await {
            archive
                .run(context, event.run_id, deadline)?
                .append(event)
                .await?;
        }
        toma::Result::Ok(())
    };
    let (report, result) = tokio::join!(execute, persist);
    result?;
    if lost.load(Ordering::Relaxed) {
        return Err(Error::Full.into());
    }
    report.output?;
    let archive = SqliteAuditArchive::open(&path).await?;
    let run = archive.run(context, report.id, deadline)?;
    let page = run.page(0, 32).await?;
    let complete = page.len() == report.events.len()
        && matches!(
            page.last().map(|e| e.kind),
            Some(AuditKind::Ended {
                status: RunStatus::Completed
            })
        );
    assert!(complete);
    assert_eq!(
        run.expire(deadline - 1).await,
        Err(Error::InvalidTransition)
    );
    let expired = run.expire(deadline).await?;
    let remaining = run.page(0, 32).await?.len();
    println!("complete={complete} expired={expired} remaining={remaining}");
    Ok(())
}

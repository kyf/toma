use rusqlite::Connection;
use tempfile::tempdir;
use toma::*;
use toma_mock::Echo;
use toma_storage_sqlite::{SqliteAuditArchive, SqliteStore};

fn context() -> AuditContext {
    AuditContext::new(u64::MAX, 2, 3, 4, 5).unwrap()
}

fn event(sequence: u64, kind: AuditKind) -> AuditEvent {
    AuditEvent {
        version: 1,
        context: context(),
        run_id: u64::MAX,
        sequence,
        step: 7,
        kind,
    }
}

fn start() -> AuditEvent {
    event(0, AuditKind::Started)
}

#[tokio::test]
async fn archive_and_checkpoint_files_are_mutually_exclusive() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("mixed.db");
    let (archive, store) = tokio::join!(SqliteAuditArchive::open(&path), SqliteStore::open(&path));
    assert_ne!(archive.is_ok(), store.is_ok());
    assert_eq!(SqliteStore::open(&path).await.is_ok(), store.is_ok());
    assert_eq!(
        SqliteAuditArchive::open(&path).await.is_ok(),
        archive.is_ok()
    );
    for name in ["audit.db", "snapshot.db"] {
        let path = dir.path().join(name);
        if name == "audit.db" {
            SqliteAuditArchive::open(&path).await?;
            assert!(matches!(
                SqliteStore::open(&path).await,
                Err(Error::Storage)
            ));
        } else {
            SqliteStore::open(&path).await?;
            assert!(matches!(
                SqliteAuditArchive::open(&path).await,
                Err(Error::Storage)
            ));
        }
    }
    Ok(())
}

#[tokio::test]
async fn real_callback_round_trips_only_sanitized_events_through_reopen() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("audit.db");
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let runtime = Runtime::new(Echo).audit(
        |_, _| Some(context()),
        move |record| tx.try_send(record).unwrap(),
    );
    let report = runtime
        .run(
            &Agent::builder("private-agent").build()?,
            &Scope::new("private-tenant", "private-subject", "private-session")?,
            "private-body",
        )
        .await;
    assert_eq!(report.status, RunStatus::Completed);
    drop(runtime);
    let expected: Vec<_> = report.events.iter().map(|e| context().project(e)).collect();
    {
        let archive = SqliteAuditArchive::open(&path).await?;
        let run = archive.run(context(), report.id, 100)?;
        while let Some(record) = rx.recv().await {
            run.append(record).await?;
        }
    }
    let reopened = SqliteAuditArchive::open(&path).await?;
    let run = reopened.run(context(), report.id, 100)?;
    let mut all = Vec::new();
    loop {
        let page = run.page(all.len() as u64, 2).await?;
        assert!(page.len() <= 2);
        if page.is_empty() {
            break;
        }
        all.extend(page);
    }
    assert_eq!(all, expected);
    for e in expected {
        run.append(e).await?;
    }
    assert_eq!(run.page(0, 64).await?, all);
    assert!(run.page(u64::MAX, 1).await?.is_empty());
    assert!(
        !std::fs::read(path)
            .unwrap()
            .windows(8)
            .any(|v| v == b"private-")
    );
    Ok(())
}

#[tokio::test]
async fn binding_and_deadline_cannot_be_substituted_for_a_live_run() -> Result<()> {
    let dir = tempdir().unwrap();
    let db = SqliteAuditArchive::open(dir.path().join("audit.db")).await?;
    let run = db.run(context(), u64::MAX, 100)?;
    run.append(start()).await?;
    for (ctx, deadline) in [
        (AuditContext::new(u64::MAX, 8, 3, 4, 5)?, 100),
        (AuditContext::new(u64::MAX, 2, 8, 4, 5)?, 100),
        (AuditContext::new(u64::MAX, 2, 3, 8, 5)?, 100),
        (AuditContext::new(u64::MAX, 2, 3, 4, 8)?, 100),
        (context(), 99),
        (context(), 101),
    ] {
        let other = db.run(ctx, u64::MAX, deadline)?;
        assert_eq!(other.page(0, 1).await, Err(Error::Denied));
        assert_eq!(other.expire(101).await, Err(Error::Denied));
        assert_eq!(
            other
                .append(AuditEvent {
                    context: ctx,
                    ..start()
                })
                .await,
            Err(Error::Denied)
        );
    }
    let other = AuditContext::new(1, 2, 3, 4, 5)?;
    assert_eq!(
        run.append(AuditEvent {
            context: other,
            ..start()
        })
        .await,
        Err(Error::Denied)
    );
    assert_eq!(
        run.append(AuditEvent {
            run_id: 1,
            ..start()
        })
        .await,
        Err(Error::Denied)
    );
    let independent = db.run(other, u64::MAX, 100)?;
    let second = AuditEvent {
        context: other,
        ..start()
    };
    independent.append(second).await?;
    assert!(run.expire(100).await?);
    assert_eq!(independent.page(0, 64).await?, [second]);
    Ok(())
}

#[tokio::test]
async fn ordering_limits_and_terminal_boundary_fail_without_advancing() -> Result<()> {
    let dir = tempdir().unwrap();
    let db = SqliteAuditArchive::open(dir.path().join("audit.db")).await?;
    assert!(matches!(db.run(context(), 0, 1), Err(Error::InvalidInput)));
    assert!(matches!(db.run(context(), 1, 0), Err(Error::InvalidInput)));
    let run = db.run(context(), u64::MAX, 100)?;
    for n in [0, 65, usize::MAX] {
        assert_eq!(run.page(0, n).await, Err(Error::InvalidInput));
    }
    for bad in [
        AuditEvent {
            version: 2,
            ..start()
        },
        event(0, AuditKind::ToolStarted),
        event(1, AuditKind::Started),
        event(
            1,
            AuditKind::Ended {
                status: RunStatus::Running,
            },
        ),
        event(u64::MAX, AuditKind::ModelFinished),
    ] {
        assert_eq!(run.append(bad).await, Err(Error::InvalidInput));
    }
    let action = event(
        1,
        AuditKind::Proposed {
            action: ActionKind::Tool,
        },
    );
    let end = event(
        2,
        AuditKind::Ended {
            status: RunStatus::Paused,
        },
    );
    assert_eq!(run.append(action).await, Err(Error::Conflict));
    assert!(run.page(0, 1).await?.is_empty());
    run.append(start()).await?;
    assert_eq!(run.append(end).await, Err(Error::Conflict));
    assert_eq!(
        run.append(AuditEvent { step: 6, ..action }).await,
        Err(Error::InvalidTransition)
    );
    run.append(action).await?;
    run.append(end).await?;
    assert_eq!(
        run.append(event(3, AuditKind::ToolStarted)).await,
        Err(Error::InvalidTransition)
    );
    assert_eq!(
        run.append(event(1, AuditKind::ToolStarted)).await,
        Err(Error::Conflict)
    );
    run.append(end).await?;
    assert_eq!(run.page(0, 64).await?, [start(), action, end]);
    Ok(())
}

#[tokio::test]
async fn independent_connections_compete_and_retirement_prevents_late_replay() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("audit.db");
    let a = SqliteAuditArchive::open(&path)
        .await?
        .run(context(), u64::MAX, 100)?;
    let b = SqliteAuditArchive::open(&path)
        .await?
        .run(context(), u64::MAX, 100)?;
    let (x, y) = tokio::join!(a.append(start()), b.append(start()));
    x?;
    y?;
    let (x, y) = tokio::join!(
        a.append(event(1, AuditKind::ToolStarted)),
        b.append(event(1, AuditKind::ModelFinished))
    );
    assert!(matches!(
        (x, y),
        (Ok(()), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(()))
    ));
    assert_eq!(a.expire(99).await, Err(Error::InvalidTransition));
    assert_eq!(b.page(0, 64).await?.len(), 2);
    let (expired, late) = tokio::join!(
        a.expire(100),
        b.append(event(
            2,
            AuditKind::Ended {
                status: RunStatus::Cancelled
            }
        ))
    );
    assert!(expired?);
    assert!(matches!(late, Ok(()) | Err(Error::InvalidTransition)));
    assert!(b.page(0, 1).await?.is_empty());
    drop((a, b));
    let c = SqliteAuditArchive::open(&path)
        .await?
        .run(context(), u64::MAX, 100)?;
    assert!(!c.expire(200).await?);
    assert_eq!(c.append(start()).await, Err(Error::InvalidTransition));
    let raw = Connection::open(path).unwrap();
    assert_eq!(
        raw.query_row("SELECT COUNT(*) FROM toma_audit_events_v1", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(
        raw.query_row(
            "SELECT binding IS NULL AND next_sequence=0 FROM toma_audit_runs_v1",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap()
    );
    Ok(())
}

#[tokio::test]
async fn failed_insert_and_failed_expiry_roll_back_the_whole_transaction() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("audit.db");
    let run = SqliteAuditArchive::open(&path)
        .await?
        .run(context(), u64::MAX, 100)?;
    let raw = Connection::open(path).unwrap();
    raw.execute_batch(
        "CREATE TRIGGER stop_append BEFORE INSERT ON toma_audit_events_v1
                       BEGIN SELECT RAISE(ABORT,'refuse'); END;",
    )
    .unwrap();
    assert_eq!(run.append(start()).await, Err(Error::Storage));
    assert!(run.page(0, 1).await?.is_empty());
    raw.execute_batch("DROP TRIGGER stop_append;").unwrap();
    run.append(start()).await?;
    raw.execute_batch(
        "CREATE TRIGGER stop_expire BEFORE UPDATE ON toma_audit_runs_v1
                       BEGIN SELECT RAISE(ABORT,'refuse'); END;",
    )
    .unwrap();
    assert_eq!(run.expire(100).await, Err(Error::Storage));
    assert_eq!(run.page(0, 1).await?, [start()]);
    raw.execute_batch("DROP TRIGGER stop_expire;").unwrap();
    assert!(run.expire(100).await?);
    Ok(())
}

#[tokio::test]
async fn corrupt_oversized_or_foreign_rows_are_never_returned() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("audit.db");
    let run = SqliteAuditArchive::open(&path)
        .await?
        .run(context(), u64::MAX, 100)?;
    run.append(start()).await?;
    let raw = Connection::open(path).unwrap();
    let mut extra = serde_json::to_value(start()).unwrap();
    extra["kind"]["text"] = serde_json::json!("private-body");
    for payload in [
        vec![0; 4096],
        serde_json::to_vec(&extra).unwrap(),
        serde_json::to_vec(&AuditEvent {
            run_id: 1,
            ..start()
        })
        .unwrap(),
        serde_json::to_vec(&AuditEvent {
            version: 2,
            ..start()
        })
        .unwrap(),
        serde_json::to_vec(&event(1, AuditKind::WriteRequested)).unwrap(),
    ] {
        raw.execute("UPDATE toma_audit_events_v1 SET event=?1", [payload])
            .unwrap();
        assert_eq!(run.page(0, 64).await, Err(Error::Storage));
        assert_eq!(run.append(start()).await, Err(Error::Storage));
        assert_eq!(
            run.append(event(1, AuditKind::ToolStarted)).await,
            Err(Error::Storage)
        );
    }
    raw.execute("DELETE FROM toma_audit_events_v1", []).unwrap();
    assert_eq!(run.page(0, 1).await, Err(Error::Storage));
    assert_eq!(run.expire(100).await, Err(Error::Storage));
    Ok(())
}

#[tokio::test]
async fn stale_header_and_a_corrupt_page_boundary_fail_closed() -> Result<()> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("audit.db");
    let run = SqliteAuditArchive::open(&path)
        .await?
        .run(context(), u64::MAX, 100)?;
    run.append(start()).await?;
    run.append(event(1, AuditKind::ToolStarted)).await?;
    run.append(event(2, AuditKind::ToolFinished)).await?;
    let raw = Connection::open(path).unwrap();
    raw.execute("UPDATE toma_audit_runs_v1 SET next_sequence=2", [])
        .unwrap();
    assert_eq!(run.page(0, 1).await, Err(Error::Storage));
    assert_eq!(run.expire(101).await, Err(Error::Storage));
    raw.execute("UPDATE toma_audit_runs_v1 SET next_sequence=3", [])
        .unwrap();
    raw.execute(
        "UPDATE toma_audit_events_v1 SET event=?1 WHERE sequence=1",
        [serde_json::to_vec(&event(
            1,
            AuditKind::Ended {
                status: RunStatus::Paused,
            },
        ))
        .unwrap()],
    )
    .unwrap();
    assert_eq!(run.page(2, 1).await, Err(Error::Storage));
    raw.execute("DELETE FROM toma_audit_runs_v1", []).unwrap();
    assert_eq!(run.page(0, 1).await, Err(Error::Storage));
    assert_eq!(run.append(start()).await, Err(Error::Storage));
    Ok(())
}

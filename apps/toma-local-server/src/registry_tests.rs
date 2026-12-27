use super::*;
use serde_json::{Value, json};
use std::fs;
use tempfile::tempdir;
use toma::Error;
use toma_mock::Echo;

const AGENT: &str = include_str!("../../../examples/hello-agent/agent.toml");
const FIRST: &str = r#"
[[templates]]
alias = "desk"
file = "current.toml"
name = "hello"
version = "v1"
"#;
const SECOND: &str = r#"
[[templates]]
alias = "preview"
file = "preview.toml"
name = "hello"
version = "v2"
"#;

fn load(manifest: &str) -> Result<Source> {
    let dir = tempdir()?;
    let root = dir.path();
    fs::write(root.join("current.toml"), AGENT)?;
    fs::write(
        root.join("preview.toml"),
        AGENT.replace("max_steps = 4", "max_steps = 1"),
    )?;
    fs::write(root.join("registry.toml"), manifest)?;
    Source::registry(&root.join("registry.toml"))
}

fn grant(tenant: &str, byte: &str, aliases: &[&str]) -> Value {
    json!({
        "tenant":tenant,"subject":"ops","session":"s",
        "bearer":byte.repeat(64),"aliases":aliases
    })
}

fn registry(grants: Vec<Value>) -> Result<Registry> {
    let data = json!({"grants":grants});
    load(&format!("{FIRST}{SECOND}"))?.authorize(format!("{data}\n").as_bytes())
}

fn owner(tenant: &str) -> Scope {
    Scope::new(tenant, "ops", "s").unwrap()
}

#[test]
fn isolated_scopes_and_shared_per_tenant_capacity_across_versions() -> Result<()> {
    let rt = Runtime::new(Echo);
    let (pool, access) = registry(vec![
        grant("north", "a", &["desk", "preview"]),
        grant("south", "b", &["preview"]),
    ])?
    .install(&rt)?;
    let _server = access.mount(&pool)?;
    let held = ["v1", "v2", "v2", "v1"]
        .into_iter()
        .map(|v| pool.spawn(owner("north"), "hello", v))
        .collect::<toma::Result<Vec<_>>>()?;
    assert!(matches!(
        pool.spawn(owner("north"), "hello", "v1"),
        Err(Error::Full)
    ));
    assert!(matches!(
        pool.spawn(owner("north"), "hello", "v2"),
        Err(Error::Full)
    ));
    assert!(matches!(
        pool.spawn(owner("south"), "hello", "v1"),
        Err(Error::Denied)
    ));
    let _other = pool.spawn(owner("south"), "hello", "v2")?;
    drop(held);
    let _released = pool.spawn(owner("north"), "hello", "v1")?;
    Ok(())
}

#[tokio::test]
async fn version_pins_keep_their_individual_step_limits() -> Result<()> {
    let rt = Runtime::new(Echo);
    let (pool, _) = registry(vec![grant("north", "a", &["desk", "preview"])])?.install(&rt)?;
    let one = pool
        .spawn(owner("north"), "hello", "v2")?
        .run_once("ticket")
        .await;
    assert_eq!(one.output, Err(Error::StepLimit));
    let two = pool
        .spawn(owner("north"), "hello", "v1")?
        .run_once("ticket")
        .await;
    assert_eq!(two.output?, json!("ticket"));
    assert_eq!(two.steps, 2);
    Ok(())
}

#[test]
fn ungranted_template_and_different_subject_or_session_cannot_spawn() -> Result<()> {
    let rt = Runtime::new(Echo);
    let (pool, _) = registry(vec![grant("north", "a", &["desk"])])?.install(&rt)?;
    for (scope, version) in [
        (owner("north"), "v2"),
        (Scope::new("north", "other", "s")?, "v1"),
        (Scope::new("north", "ops", "other")?, "v1"),
        (owner("south"), "v1"),
    ] {
        assert!(matches!(
            pool.spawn(scope, "hello", version),
            Err(Error::Denied)
        ));
    }
    Ok(())
}

#[test]
fn duplicate_pin_duplicate_alias_and_name_drift_reject_the_whole_manifest() {
    for bad in [
        SECOND.replace("v2", "v1"),
        SECOND.replace(r#""preview""#, r#""desk""#),
        SECOND.replace("hello", "other"),
        SECOND.replace("preview.toml", "missing.toml"),
        format!("{SECOND}\nlisten = true"),
    ] {
        assert!(load(&format!("{FIRST}{bad}")).is_err());
    }
    assert!(load("templates = []").is_err());
    assert!(load(&FIRST.repeat(MAX_TEMPLATES + 1)).is_err());
}

#[test]
fn registry_does_not_resolve_files_outside_its_directory() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path().join("registry");
    fs::create_dir(&root)?;
    let outside = dir.path().join("outside.toml");
    fs::write(&outside, AGENT)?;
    let manifest = root.join("registry.toml");
    fs::write(&manifest, FIRST.replace("current.toml", "../outside.toml"))?;
    assert!(Source::registry(&manifest).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("current.toml"))?;
        fs::write(&manifest, FIRST)?;
        assert!(Source::registry(&manifest).is_err());
    }
    Ok(())
}

#[test]
fn no_permission_union_for_reused_scope_or_credentials() {
    for second in [
        grant("north", "b", &["preview"]),
        grant("south", "a", &["preview"]),
        grant("south", "b", &["desk", "desk"]),
        grant("south", "b", &["unknown"]),
        grant("south", "b", &[]),
        grant("south", "z", &["preview"]),
    ] {
        assert!(registry(vec![grant("north", "a", &["desk"]), second]).is_err());
    }
    assert!(registry(vec![]).is_err());
}

#[test]
fn strict_versioned_input_and_legacy_limits() -> Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("current.toml");
    fs::write(&file, AGENT)?;
    let original = json!({"tenant":"north","subject":"ops","session":"s","alias":"desk","version":"v1","bearer":"a".repeat(64)});
    let old = format!("{original}\n");
    assert!(Source::single(&file)?.authorize(old.as_bytes()).is_ok());
    assert!(load(FIRST)?.authorize(old.as_bytes()).is_err());
    let data = json!({"grants":[grant("north","a",&["desk"])]});
    assert!(
        Source::single(&file)?
            .authorize(format!("{data}\n").as_bytes())
            .is_err()
    );
    let padded = format!("{}{original}\n", " ".repeat(4096));
    assert!(Source::single(&file)?.authorize(padded.as_bytes()).is_err());
    assert!(
        load(FIRST)?
            .authorize(format!("{}{data}\n", " ".repeat(MAX_FILE)).as_bytes())
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn denied_alias_does_not_enter_runtime_and_held_quota_blocks_other_versions() -> Result<()> {
    use bytes::Bytes;
    use http::{Request, header};
    use http_body_util::Full;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let events = Arc::new(AtomicUsize::new(0));
    let observed = events.clone();
    let rt = Runtime::new(Echo).observe(move |_| {
        observed.fetch_add(1, Ordering::Relaxed);
    });
    let (pool, access) = registry(vec![
        grant("north", "a", &["desk", "preview"]),
        grant("south", "b", &["desk"]),
    ])?
    .install(&rt)?;
    let server = access.mount(&pool)?;
    let call = |byte: &str, alias: &str| {
        let req = Request::post("/v1/runs")
            .header(header::AUTHORIZATION, format!("Bearer {}", byte.repeat(64)))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(
                json!({"input":"ticket","agent":alias}).to_string(),
            )))
            .unwrap();
        server.handle(req)
    };
    assert_eq!(call("b", "preview").await.status(), 403);
    assert_eq!(call("c", "desk").await.status(), 401);
    assert_eq!(events.load(Ordering::Relaxed), 0);
    let held = (0..4)
        .map(|_| pool.spawn(owner("north"), "hello", "v2"))
        .collect::<toma::Result<Vec<_>>>()?;
    assert_eq!(call("a", "desk").await.status(), 429);
    assert_eq!(events.load(Ordering::Relaxed), 0);
    assert_eq!(call("b", "desk").await.status(), 200);
    assert!(events.load(Ordering::Relaxed) > 0);
    drop(held);
    assert_eq!(call("a", "desk").await.status(), 200);
    assert_eq!(call("a", "preview").await.status(), 502);
    Ok(())
}

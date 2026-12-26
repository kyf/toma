use std::time::Duration;
use toma::{
    Agent, AgentTemplate, ArtifactAccess as Access, Error, InstanceLimits, InstancePool, Reply,
    Result, Runtime, Scope, Workspace,
};
use toma_mock::{Echo, Scripted};
use toma_storage_temporary::TemporaryFiles;

const PATCH: &str = "--- a/add.rs\n+++ b/add.rs\n@@ -1 +1 @@\n-a - b\n+a + b\n";

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let author = Scope::new("demo", "author", "fix-17")?;
    let reviewer = Scope::new("demo", "reviewer", "fix-17")?;
    let owner = Scope::new("demo", "maintainer", "fix-17")?;
    let limits = InstanceLimits {
        max_live_per_tenant: 2,
        max_depth: 0,
        max_pairs: 1,
        tree_steps: 2,
        lifetime: Duration::from_secs(10),
    };
    let author_rt = Runtime::new(Scripted(vec![Reply::Final(PATCH.into())]));
    let review_rt = Runtime::new(Echo);
    let template = |name: &'static str| {
        AgentTemplate::new(Agent::builder(name).build()?, "v1", move |s, parent| {
            s.tenant == "demo" && s.session == "fix-17" && s.subject == name && parent.is_none()
        })
    };
    let pool = InstancePool::new(&author_rt, limits)?.register(template("author")?)?;
    let reviewers = InstancePool::new(&review_rt, limits)?.register(template("reviewer")?)?;
    let mut root = pool.spawn(author.clone(), "author", "v1")?;
    let files = Workspace::new(
        owner.clone(),
        root.cancellation(),
        2,
        4096,
        TemporaryFiles,
        |actor, name, access| {
            name == "fix.patch"
                && matches!(
                    (actor.subject.as_str(), access),
                    ("author", Access::Stage)
                        | ("reviewer", Access::Review)
                        | ("maintainer", Access::Deliver)
                )
        },
    )?;
    let draft = files.stage(&author, "fix.patch", None, b"draft")?;
    files.review(&reviewer, &draft, |_| false)?;
    assert_eq!(files.deliver(&owner, &draft), Err(Error::Denied));

    let candidate = root.send("Correct the arithmetic in add.rs").await.output?;
    let patch = candidate.as_str().ok_or(Error::InvalidOutput)?;
    let reference = files.stage(&author, "fix.patch", Some(&draft), patch.as_bytes())?;
    files
        .review_async(&reviewer, &reference, async |bytes| {
            let text = std::str::from_utf8(bytes).map_err(|_| Error::InvalidInput)?;
            let report = reviewers
                .spawn(reviewer.clone(), "reviewer", "v1")?
                .run_once(text)
                .await;
            // The host owns the acceptance rule. No generated code is run.
            Ok(text == PATCH && report.output? == PATCH)
        })
        .await?;
    assert_eq!(files.deliver(&owner, &reference)?, PATCH.as_bytes());
    root.cancellation().cancel();
    files.cleanup_on_cancel().await?;
    assert_eq!(files.deliver(&owner, &reference), Err(Error::Cancelled));
    println!(
        "{} revision={} review=accepted cleaned=true",
        reference.name(),
        reference.revision()
    );
    Ok(())
}

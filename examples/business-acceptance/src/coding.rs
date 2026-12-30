use super::{Check, Fixture, runtime};
use serde_json::{Value, json};
use std::time::Duration;
use toma::{
    Action, Agent, ArtifactAccess as Access, Cancellation, Error, ProcessLimits, ProcessSupervisor,
    Result, Runtime, Scope, Strategy, ToolCall, ToolSpec, Turn, Workspace,
};
use toma_docker::Docker;
use toma_mcp::IsolatedTool;
use toma_mock::Echo;
use toma_storage_temporary::TemporaryFiles;

const PREFIX: &str = "--- a/calc.py\n+++ b/calc.py\n@@ -2 +2 @@\n-    return a - b\n+    return a ";
const TOOL: &str = "build__check_patch";

/// The model cannot choose the checker, command, test data, or pass criteria.
struct Review;
impl Strategy for Review {
    fn decide(&self, history: &[Turn]) -> Result<Action> {
        match history.last() {
            Some(Turn::User(patch)) => Ok(Action::CallTool(ToolCall {
                name: TOOL.into(),
                id: "build".into(),
                arguments: json!({"patch":patch}),
            })),
            Some(Turn::ToolResult { call_id, output }) if call_id == "build" => {
                Ok(Action::Complete(output["structuredContent"].clone()))
            }
            _ => Err(Error::Protocol),
        }
    }
}

fn isolated_checker() -> Result<IsolatedTool> {
    let image = std::env::var("TOMA_TEST_IMAGE").map_err(|_| Error::Sandbox)?;
    let process = ProcessSupervisor::new(
        Docker::from_trusted_image(&image)?,
        ProcessLimits {
            wall_time: Duration::from_secs(15),
            cpu_time: Duration::from_secs(15),
            memory_bytes: 268435456,
            max_processes: 16,
            output_bytes: 32768,
            cleanup_time: Duration::from_secs(12),
        },
    )?;
    let spec: Value =
        serde_json::from_str(include_str!("../fixture/tool.json")).map_err(|_| Error::Protocol)?;
    IsolatedTool::new(
        process,
        "build",
        ToolSpec {
            name: "check_patch".into(),
            description: "Check a single arithmetic patch in a private guest".into(),
            input_schema: spec["inputSchema"].clone(),
        },
        Some(spec["outputSchema"].clone()),
    )
}

fn checker() -> Result<Runtime> {
    Runtime::new(Echo).sandbox(isolated_checker()?).map(|rt| {
        rt.policy(|scope: &Scope, _: &Action| {
            scope.tenant == "lab" && scope.subject == "reviewer" && scope.session == "fix-1"
        })
    })
}

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Candidate {
    patch: String,
}

pub async fn check(live: bool) -> Check<Value> {
    let author = Scope::new("lab", "author", "fix-1")?;
    let reviewer = Scope::new("lab", "reviewer", "fix-1")?;
    let owner = Scope::new("lab", "owner", "fix-1")?;
    if !live {
        skill_check(&reviewer).await?;
    }
    let token = Cancellation::default();
    let files = Workspace::new(
        owner.clone(),
        token.clone(),
        1,
        1024,
        TemporaryFiles,
        |who, name, access| {
            name == "fix.patch"
                && matches!(
                    (who.subject.as_str(), access),
                    ("author", Access::Stage)
                        | ("reviewer", Access::Review)
                        | ("owner", Access::Deliver)
                )
        },
    )?;
    let review = Agent::builder("check")
        .strategy(Review)
        .isolated_tool(TOOL)
        .max_steps(2)
        .timeout_ms(30000)
        .build()?;
    let evaluator = checker()?;
    let test = async |patch: &str| -> Result<Value> {
        evaluator.run(&review, &reviewer, patch).await.output
    };
    let bad = format!("{PREFIX}* b\n");
    let original = files.stage(&author, "fix.patch", None, bad.as_bytes())?;
    assert_eq!(
        files.review(&author, &original, |_| true),
        Err(Error::Denied)
    );
    files
        .review_async(&reviewer, &original, async |bytes| {
            let result = test(std::str::from_utf8(bytes).map_err(|_| Error::InvalidInput)?).await?;
            if result != json!({"built":true,"passed":0}) {
                return Err(Error::InvalidOutput);
            }
            Ok(false)
        })
        .await?;
    assert_eq!(files.deliver(&owner, &original), Err(Error::Denied));
    let unsupported = test("--- a/unapproved.py\n").await?;
    assert_eq!(unsupported, json!({"built":false,"passed":0}));
    let rt = runtime(
        live,
        Fixture::Text(json!({"patch":format!("{PREFIX}+ b\n")})),
    )?
    .output::<Candidate, _>("patch", |_, c| {
        c.patch.len() <= 512 && c.patch.starts_with(PREFIX)
    })?;
    let authoring=Agent::builder("coder").instructions("Replace the subtraction in add with addition. Return a patch field only. Use the supplied prefix verbatim, append the operator, a space, b and one line feed.").output("patch").build()?;
    let prompt = format!(
        "File calc.py\n{}\nPatch prefix (JSON string): {}",
        include_str!("../fixture/calc.py"),
        json!(PREFIX)
    );
    let candidate: Candidate =
        serde_json::from_value(rt.run(&authoring, &author, &prompt).await.output?)?;
    let patch = candidate.patch.as_bytes();
    let current = files.stage(&author, "fix.patch", Some(&original), patch)?;
    files
        .review_async(&reviewer, &current, async |bytes| {
            let result = test(std::str::from_utf8(bytes).map_err(|_| Error::InvalidInput)?).await?;
            Ok(result == json!({"built":true,"passed":4}))
        })
        .await?;
    if files.deliver(&owner, &current)? != patch {
        return Err(Error::InvalidOutput.into());
    }
    assert!(files.deliver(&owner, &original).is_err());
    token.cancel();
    files.cleanup_on_cancel().await?;
    assert_eq!(files.deliver(&owner, &current), Err(Error::Cancelled));
    Ok(
        json!({"domain":"coding","sandbox":"docker","mcp":true,"revision":current.revision(),"tests":4,"bad_patch_denied":true,"unknown_path_denied":true,"cleaned":true}),
    )
}

// The offline gate also exercises the Skill route into the same fixed Docker guest.
// Neither command selection nor the verdict comes from a remote model.
async fn skill_check(reviewer: &Scope) -> Result<()> {
    use toma::{ModelCapabilities, ModelProvider, ModelRequest, Reply, Skill, async_trait};
    struct Probe;
    #[async_trait]
    impl ModelProvider for Probe {
        fn capabilities(&self) -> ModelCapabilities {
            ModelCapabilities { tool_calling: true }
        }
        async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
            if req.tools.len() != 1 || req.tools[0].name != "skill_run_script" {
                return Err(Error::Protocol);
            }
            match req.history.last() {
                Some(Turn::User(patch)) => Ok(Reply::Call(ToolCall {
                    id: "verify".into(),
                    name: "skill_run_script".into(),
                    arguments: json!({"skill":"review","script":TOOL,"arguments":{"patch":patch}}),
                })),
                Some(Turn::ToolResult { output, .. }) => {
                    Ok(Reply::Final(output["structuredContent"].clone()))
                }
                _ => Err(Error::Protocol),
            }
        }
    }
    let patch = format!("{PREFIX}+ b\n");
    let expected = reviewer.clone();
    let approved = json!({"patch":patch});
    let runtime = Runtime::new(Probe)
        .skill(Skill::parse(
            "---\nname: review\ndescription: Check a patch\n---\nRun the pinned test suite.",
        )?)?
        .skill_script("review", isolated_checker()?, move |scope, call| {
            *scope == expected && call.arguments == approved
        })?;
    let agent = Agent::builder("probe")
        .explicit_skill("review")
        .isolated_tool(TOOL)
        .max_steps(4)
        .build()?;
    let result = runtime
        .run_with_skills(&agent, reviewer, &patch, &["review"])
        .await
        .output?;
    if result != json!({"built":true,"passed":4}) {
        return Err(Error::InvalidOutput);
    }
    eprintln!("skill=review sandbox=docker mcp=ok tests=4");
    Ok(())
}

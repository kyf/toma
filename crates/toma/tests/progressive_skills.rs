//! The model never selects a root, a filename or an executable.
use serde_json::{Value, json};
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
};
use tempfile::{TempDir, tempdir};
use toma::*;
use toma_mock::Scripted;

fn who() -> Scope {
    Scope::new("tenant", "desk", "case").unwrap()
}
fn skill(name: &str) -> Skill {
    Skill::parse(&format!(
        "---\nname: {name}\ndescription: {name} instructions\n---\nbody-{name}"
    ))
    .unwrap()
}
fn files() -> (TempDir, SkillCatalog) {
    let root = tempdir().unwrap();
    for (name, body) in [
        ("returns", "handle-returns"),
        ("invalid", ""),
        ("hidden", "secret"),
        ("explicit", "manual"),
    ] {
        let dir = root.path().join(name);
        fs::create_dir_all(dir.join("references")).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: tickets\n---\n{body}"),
        )
        .unwrap();
        fs::write(dir.join("references/file.txt"), "only as data").unwrap();
    }
    let catalog = SkillCatalog::discover(root.path()).unwrap();
    (root, catalog)
}
fn call(id: &str, name: &str, arguments: Value) -> Reply {
    Reply::Call(ToolCall {
        id: id.into(),
        name: name.into(),
        arguments,
    })
}
fn search() -> Reply {
    call("1", "skill_search", json!({"query":"returns"}))
}
fn activate(name: &str) -> Reply {
    call("2", "skill_activate", json!({"skill":name}))
}
fn read(name: &str) -> Reply {
    call(
        "3",
        "skill_read_resource",
        json!({"skill":"returns","resource":name}),
    )
}
fn run() -> Reply {
    call(
        "4",
        "skill_run_script",
        json!({"skill":"returns","script":"calculate","arguments":{"value":3}}),
    )
}
fn done() -> Reply {
    Reply::Final(json!("done"))
}

#[test]
fn modes_are_exclusive_and_old_toml_stays_canonical() -> Result<()> {
    let a = Agent::from_toml(
        r#"[agent]
name="desk"
skills=["base"]
available_skills=["returns"]
explicit_skills=["manual"]
skill_resources=["rules"]
"#,
    )?;
    let b = Agent::builder("desk")
        .always_skill("base")
        .available_skill("returns")
        .explicit_skill("manual")
        .skill_resource("rules")
        .build()?;
    assert!(a.definition() == b.definition());
    assert!(
        Agent::builder("a")
            .skill("a")
            .available_skill("a")
            .build()
            .is_err()
    );
    assert!(
        Agent::builder("a")
            .available_skill("a")
            .explicit_skill("a")
            .build()
            .is_err()
    );
    assert!(
        Agent::builder("a")
            .skill_resource("r")
            .skill_resource("r")
            .build()
            .is_err()
    );
    let old = serde_json::to_value(Agent::builder("a").skill("old").build()?.definition()).unwrap();
    for new in ["available_skills", "explicit_skills", "skill_resources"] {
        assert!(old.get(new).is_none())
    }
    Ok(())
}

struct Inspect;
#[async_trait]
impl ModelProvider for Inspect {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities { tool_calling: true }
    }
    async fn generate(&self, r: ModelRequest<'_>) -> Result<Reply> {
        assert!(
            r.instructions
                .starts_with("rules\n\n[skill base]\nbody-base")
        );
        assert!(!r.instructions.contains("only as data"));
        assert!(!r.instructions.contains("secret"));
        assert!(!r.instructions.contains("manual"));
        let names = r.tools.iter().map(|s| s.name.as_str()).collect::<Vec<_>>();
        assert!(names.contains(&"lookup") && names.contains(&"skill_search"));
        Ok(match r.history.last().unwrap() {
            Turn::User(_) => {
                assert!(!r.instructions.contains("handle-returns"));
                assert!(!names.contains(&"skill_read_resource"));
                assert!(!names.contains(&"skill_activate"));
                call("1", "skill_search", json!({"query":"*"}))
            }
            Turn::ToolResult { call_id, output } if call_id == "1" => {
                assert_eq!(
                    output["skills"],
                    json!([{"name":"invalid","description":"tickets"},{"name":"returns","description":"tickets"}])
                );
                assert!(!r.instructions.contains("handle-returns"));
                assert!(names.contains(&"skill_activate"));
                activate("returns")
            }
            Turn::ToolResult { call_id, output } if call_id == "2" => {
                assert_eq!(output, &json!({"active":"returns"}));
                assert!(r.instructions.ends_with("[skill returns]\nhandle-returns"));
                assert!(names.contains(&"skill_read_resource"));
                assert!(!format!("{:?}", r.tools).contains("file.txt"));
                read("rules")
            }
            Turn::ToolResult { call_id, output } if call_id == "3" => {
                assert_eq!(output["text"], "only as data");
                assert_eq!(r.instructions.matches("handle-returns").count(), 1);
                done()
            }
            _ => return Err(Error::Protocol),
        })
    }
}
#[tokio::test]
async fn lazy_catalog_search_activation_and_resource_reset_each_turn() -> Result<()> {
    let (_root, catalog) = files();
    let rt = Runtime::new(Inspect)
        .skill(skill("base"))?
        .skill_catalog(catalog)?
        .skill_access(|s, name| s == &who() && name != "hidden")?
        .skill_resource("returns", "rules", "references/file.txt", |s| s == &who())?
        .tool_search("lookup", 3)?
        .plan_updates("progress", |_, _, _| Ok(()))?
        .audit(
            |_, _| AuditContext::new(1, 2, 3, 4, 5).ok(),
            |event| {
                let s = serde_json::to_string(&event).unwrap();
                for secret in ["returns", "manual", "only as data", "file.txt"] {
                    assert!(!s.contains(secret))
                }
            },
        );
    let a = Agent::builder("support")
        .instructions("rules")
        .skill("base")
        .tool("lookup")
        .tool("progress")
        .available_skill("hidden")
        .available_skill("returns")
        .available_skill("invalid")
        .explicit_skill("explicit")
        .skill_resource("rules")
        .build()?;
    let mut s = rt.session(&a, who(), 4)?;
    for input in ["one", "two"] {
        let report = s.send(input).await;
        assert_eq!(report.output?, "done");
        assert_eq!(report.steps, 8);
        assert_eq!(report.events.iter().filter(|e|matches!(&e.kind,EventKind::SkillActivated{name,mode:SkillMode::OnDemand} if name=="returns")).count(),1);
    }
    Ok(())
}

struct Manual;
#[async_trait]
impl ModelProvider for Manual {
    async fn generate(&self, r: ModelRequest<'_>) -> Result<Reply> {
        assert!(r.tools.is_empty());
        Ok(Reply::Final(json!(r.instructions.contains("body-staff"))))
    }
}
#[tokio::test]
async fn explicit_selection_requires_permission_and_never_sticks() -> Result<()> {
    let rt = Runtime::new(Manual)
        .skill(skill("staff"))?
        .skill(skill("private"))?;
    let agent = Agent::builder("desk").explicit_skill("staff").build()?;
    for names in [&["staff", "staff"][..], &["private"], &["bogus"]] {
        assert_eq!(
            rt.run_with_skills(&agent, &who(), "x", names).await.output,
            Err(Error::Denied)
        );
    }
    let mut session = rt.session(&agent, who(), 3)?;
    assert_eq!(
        session.send_with_skills("now", &["staff"]).await.output?,
        true
    );
    assert_eq!(session.send("staff").await.output?, false);
    Ok(())
}

#[tokio::test]
async fn invalid_or_stale_requests_never_load_a_body() -> Result<()> {
    let a = Agent::builder("a")
        .available_skill("returns")
        .available_skill("other")
        .explicit_skill("staff")
        .build()?;
    for (messages, error) in [
        (vec![activate("returns")], Error::Denied),
        (vec![search(), activate("staff")], Error::Denied),
        (vec![search(), activate("other")], Error::Denied),
        (
            vec![
                search(),
                call("5", "skill_search", json!({"query":"other"})),
                activate("returns"),
            ],
            Error::Denied,
        ),
        (vec![read("rules")], Error::Denied),
        (
            vec![call("1", "skill_search", json!({"query":"  "}))],
            Error::InvalidInput,
        ),
        (
            vec![call(
                "1",
                "skill_search",
                json!({"query":"*","path":"/tmp"}),
            )],
            Error::InvalidInput,
        ),
        (
            vec![
                search(),
                call(
                    "2",
                    "skill_activate",
                    json!({"skill":"returns","path":"other"}),
                ),
            ],
            Error::InvalidInput,
        ),
    ] {
        let rt = Runtime::new(Scripted(messages))
            .skill(skill("returns"))?
            .skill(skill("other"))?
            .skill(skill("staff"))?;
        let r = rt.run(&a, &who(), "ask").await;
        assert_eq!(r.output, Err(error));
        assert!(
            !r.events
                .iter()
                .any(|e| matches!(e.kind, EventKind::SkillActivated { .. }))
        );
    }
    Ok(())
}

#[tokio::test]
async fn active_skill_does_not_grant_files_or_extra_tool_rights() -> Result<()> {
    for message in [
        read("../other"),
        read("hidden"),
        call("3", "write_record", json!({})),
        run(),
    ] {
        let (_root, catalog) = files();
        let rt = Runtime::new(Scripted(vec![search(), activate("returns"), message]))
            .skill_catalog(catalog)?
            .skill_resource("returns", "rules", "references/file.txt", |_| true)?
            .skill_resource("returns", "hidden", "references/file.txt", |_| true)?;
        let a = Agent::builder("a")
            .available_skill("returns")
            .skill_resource("rules")
            .build()?;
        assert_eq!(rt.run(&a, &who(), "a").await.output, Err(Error::Denied));
    }
    Ok(())
}
#[tokio::test]
async fn dynamic_content_is_charged_to_context_and_steps() -> Result<()> {
    let rt = Runtime::new(Scripted(vec![search(), activate("returns"), done()])).skill(
        Skill::parse(&format!(
            "---\nname: returns\ndescription: short\n---\n{}",
            "z".repeat(8192)
        ))?,
    )?;
    for (steps, bytes, err) in [(8, 4096, Error::ContextLimit), (3, 30000, Error::StepLimit)] {
        let a = Agent::builder("a")
            .available_skill("returns")
            .max_context_bytes(bytes)
            .max_steps(steps)
            .build()?;
        let r = rt.run(&a, &who(), "hi").await;
        assert_eq!(r.output, Err(err));
        assert_eq!(
            r.events
                .iter()
                .filter(|e| e.kind == EventKind::ModelFinished)
                .count(),
            2
        );
    }
    Ok(())
}
#[tokio::test]
async fn revocation_after_search_or_read_stops_the_next_model_request() -> Result<()> {
    for on_read in [false, true] {
        let (_root, catalog) = files();
        let live = Arc::new(AtomicBool::new(true));
        let (skill_ok, file_ok) = (live.clone(), live.clone());
        let rt = Runtime::new(Scripted(vec![
            search(),
            activate("returns"),
            read("rules"),
            done(),
        ]))
        .skill_catalog(catalog)?
        .skill_access(move |_, _| on_read || skill_ok.load(SeqCst))?
        .skill_resource("returns", "rules", "references/file.txt", move |_| {
            file_ok.load(SeqCst)
        })?
        .observe(move |e| {
            if let EventKind::ToolFinished { name } = &e.kind
                && name
                    == if on_read {
                        "skill_read_resource"
                    } else {
                        "skill_search"
                    }
            {
                live.store(false, SeqCst)
            }
        });
        let a = Agent::builder("a")
            .available_skill("returns")
            .skill_resource("rules")
            .build()?;
        let r = rt.run(&a, &who(), "test").await;
        assert_eq!(r.output, Err(Error::Denied));
        assert_eq!(
            r.events
                .iter()
                .filter(|e| e.kind == EventKind::ModelFinished)
                .count(),
            if on_read { 3 } else { 1 }
        );
    }
    Ok(())
}

struct Guest(Arc<AtomicUsize>);
#[async_trait]
impl Sandbox for Guest {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "calculate".into(),
            description: "fixed guest".into(),
            input_schema: json!({"type":"object"}),
        }
    }
    async fn execute(&self, c: ToolCall) -> Result<Value> {
        assert_eq!(c.name, "calculate");
        assert_eq!(c.arguments, json!({"value":3}));
        self.0.fetch_add(1, SeqCst);
        Ok(json!(6))
    }
}
#[tokio::test]
async fn sandbox_requires_all_grants_and_policy_for_the_actual_guest() -> Result<()> {
    for case in [
        "ok",
        "no-agent-grant",
        "inactive",
        "direct",
        "approval",
        "guest-policy",
        "outer-policy",
        "wrong-skill",
        "as-native",
    ] {
        let count = Arc::new(AtomicUsize::new(0));
        let message = match case {
            "direct" => call("d", "calculate", json!({"value":3})),
            "wrong-skill" => call(
                "w",
                "skill_run_script",
                json!({"skill":"other","script":"calculate","arguments":{}}),
            ),
            _ => run(),
        };
        let rt=Runtime::new(Scripted(vec![message,done()])).skill(skill("returns"))?.skill(skill("other"))?
            .skill_script("returns",Guest(count.clone()),move|scope,call|scope==&who() && call.name=="calculate" && case!="approval")?
            .policy(move|_:&Scope,a:&Action|!matches!(a,Action::CallTool(t) if case=="guest-policy"&&t.name=="calculate" || case=="outer-policy"&&t.name=="skill_run_script"));
        let a = Agent::builder("a").skill("other");
        let a = if case == "inactive" {
            a.available_skill("returns")
        } else {
            a.skill("returns")
        };
        let a = match case {
            "no-agent-grant" => a,
            "as-native" => a.tool("calculate"),
            _ => a.isolated_tool("calculate"),
        }
        .build()?;
        let r = rt.run(&a, &who(), "x").await;
        assert_eq!(count.load(SeqCst), usize::from(case == "ok"), "{case}");
        if case == "ok" {
            assert_eq!(r.output?, "done")
        } else {
            assert_eq!(r.output, Err(Error::Denied), "{case}")
        }
    }
    Ok(())
}

#[tokio::test]
async fn alias_binding_and_text_limits_are_checked_before_disclosure() -> Result<()> {
    for bytes in [vec![b'X'; 8193], vec![0xff], vec![0], b"   ".to_vec()] {
        let (root, catalog) = files();
        fs::write(root.path().join("returns/references/file.txt"), bytes).unwrap();
        let rt = Runtime::new(Scripted(vec![read("rules"), done()]))
            .skill_catalog(catalog)?
            .skill_resource("returns", "rules", "references/file.txt", |_| true)?;
        let a = Agent::builder("a")
            .skill("returns")
            .skill_resource("rules")
            .build()?;
        assert_eq!(
            rt.run(&a, &who(), "test").await.output,
            Err(Error::InvalidInput)
        );
    }
    for path in ["scripts/anything", "references/../SKILL.md", "/tmp/source"] {
        let (_root, catalog) = files();
        assert!(matches!(
            Runtime::new(Manual).skill_catalog(catalog)?.skill_resource(
                "returns",
                "rules",
                path,
                |_| true
            ),
            Err(Error::Denied)
        ));
    }
    Ok(())
}

#[tokio::test]
async fn activation_is_trusted_only_after_policy_and_metadata_recheck() -> Result<()> {
    for revoked in [false, true] {
        let (root, catalog) = files();
        let rt = Runtime::new(Scripted(vec![search(), activate("returns"), done()]))
            .skill_catalog(catalog)?
            .policy(move |_: &Scope, a: &Action| {
                !revoked || !matches!(a,Action::CallTool(c) if c.name=="skill_activate")
            });
        fs::write(
            root.path().join("returns/SKILL.md"),
            "---\nname: returns\ndescription: changed\n---\nextra instructions",
        )
        .unwrap();
        let a = Agent::builder("a").available_skill("returns").build()?;
        let r = rt.run(&a, &who(), "x").await;
        if revoked {
            assert_eq!(r.output, Err(Error::Denied))
        } else {
            assert!(matches!(r.output, Err(Error::Config(_))))
        }
        assert!(
            !r.events
                .iter()
                .any(|e| matches!(e.kind, EventKind::SkillActivated { .. }))
        );
    }
    Ok(())
}

#[tokio::test]
async fn script_approval_rechecks_cancellation_before_execution() -> Result<()> {
    let count = Arc::new(AtomicUsize::new(0));
    let cancel = Cancellation::default();
    let signal = cancel.clone();
    let rt = Runtime::new(Scripted(vec![run(), done()]))
        .skill(skill("returns"))?
        .skill_script("returns", Guest(count.clone()), move |_, _| {
            signal.cancel();
            true
        })?;
    let a = Agent::builder("a")
        .always_skill("returns")
        .isolated_tool("calculate")
        .build()?;
    assert_eq!(
        rt.run_with(&a, &who(), "x", &cancel).await.output,
        Err(Error::Cancelled)
    );
    assert_eq!(count.load(SeqCst), 0);
    Ok(())
}

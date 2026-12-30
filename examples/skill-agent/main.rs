use toma::{
    Agent, Error, EvidenceRequest, KnowledgeBase, ModelProvider, ModelRequest, Reply, Result,
    Runtime, Scope, SkillCatalog, SkillReference, Turn, async_trait,
};

struct Preview;
#[async_trait]
impl ModelProvider for Preview {
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        let Some(Turn::User(data)) = req.history.last() else {
            return Err(Error::Protocol);
        };
        let packet: serde_json::Value = serde_json::from_str(data).map_err(|_| Error::Protocol)?;
        assert_eq!(
            packet["knowledge"][0]["citation"]["source"],
            "skill:summary"
        );
        assert_eq!(packet["knowledge"][0]["citation"]["version"], "v1");
        assert!(!req.instructions.contains("pending ticket"));
        assert!(req.tools.is_empty());
        // Local preview only. Production adapters must not print instructions by default.
        Ok(Reply::Final(req.instructions.to_owned().into()))
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    toma::init_logging_from_env()?;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/skill-agent");
    let catalog = SkillCatalog::discover(root)?;
    let skill = catalog.load("summary")?;
    let agent = Agent::builder("support").skill("summary").build()?;
    let scope = Scope::new("demo", "user", "s")?;
    let reference =
        SkillReference::load(&catalog, "summary", "v1", "status", "references/status.md")?;
    let mut kb = KnowledgeBase::new(|who, purpose, id| {
        who.tenant == "demo" && purpose == "support" && id.version == "v1"
    });
    reference.index(&mut kb, &scope, "support", |_, _, id, text| {
        id.source == "skill:summary"
            && id.fragment == "status"
            && text.trim() == "A pending ticket needs a next action and an owner."
    })?;
    let hits = kb.search(&scope, "support", "pending", 1, 256)?;
    let packet = EvidenceRequest::new(&hits)
        .prepare(&scope, "support", "T-42", 512)
        .await?;
    let report = Runtime::new(Preview)
        .skill(skill)?
        .run(&agent, &scope, packet.input(&scope, "support").await?)
        .await;
    println!("{}", report.output?);
    Ok(())
}

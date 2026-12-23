use toma::{
    Agent, ModelProvider, ModelRequest, Reply, Result, Runtime, Scope, SkillCatalog, async_trait,
};

struct Preview;
#[async_trait]
impl ModelProvider for Preview {
    async fn generate(&self, req: ModelRequest<'_>) -> Result<Reply> {
        // Local preview only. Production adapters must not print instructions by default.
        Ok(Reply::Final(req.instructions.to_owned().into()))
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/skill-agent");
    let catalog = SkillCatalog::discover(root)?;
    let skill = catalog.load("summary")?;
    let agent = Agent::builder("support").skill("summary").build()?;
    let scope = Scope::new("demo", "user", "s")?;
    let report = Runtime::new(Preview)
        .skill(skill)?
        .run(&agent, &scope, "T-42")
        .await;
    println!("{}", report.output?);
    Ok(())
}

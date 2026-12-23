use toma::{Agent, ModelProvider, ModelRequest, Reply, Result, Runtime, Scope, Skill, async_trait};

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
    let skill = Skill::parse(include_str!("summary/SKILL.md"))?;
    let agent = Agent::builder("support").skill("summary").build()?;
    let scope = Scope::new("demo", "user", "s")?;
    let report = Runtime::new(Preview)
        .skill(skill)?
        .run(&agent, &scope, "T-42")
        .await;
    println!("{}", report.output?);
    Ok(())
}

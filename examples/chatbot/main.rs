use toma::{Agent, ModelProvider, ModelRequest, Reply, Result, Runtime, Scope, Turn, async_trait};
struct Recall;
#[async_trait]
impl ModelProvider for Recall {
    async fn generate(&self, request: ModelRequest<'_>) -> Result<Reply> {
        let questions = request
            .history
            .iter()
            .filter_map(|t| match t {
                Turn::User(s) => Some(s.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        Ok(Reply::Final(questions.join(" -> ").into()))
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let agent = Agent::builder("chat").build()?;
    let rt = Runtime::new(Recall);
    let mut session = rt.session(&agent, Scope::new("demo", "user", "chat")?, 1)?;
    for input in ["first", "second", "third"] {
        println!("{}", session.send(input).await.output?)
    }
    Ok(())
}

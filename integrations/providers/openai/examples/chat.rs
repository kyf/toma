use toma::{Agent, Runtime, Scope};
use toma_openai::OpenAi;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let provider = OpenAi::new(
        std::env::var("OPENAI_MODEL")?,
        std::env::var("OPENAI_API_KEY")?,
    )?;
    let agent = Agent::builder("hello")
        .instructions("Reply with a short greeting.")
        .build()?;
    let scope = Scope::new("demo", "user", "once")?;
    let report = Runtime::new(provider).run(&agent, &scope, "Hello").await;
    println!("{}", report.output?);
    Ok(())
}

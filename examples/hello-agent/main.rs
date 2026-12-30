use toma::{Agent, Result, Runtime, Scope};
use toma_mock::Echo;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    toma::init_logging_from_env()?;
    let agent = Agent::builder("hello").build()?;
    let scope = Scope::new("demo", "user", "once")?;
    let report = Runtime::new(Echo).run(&agent, &scope, "Hello, Toma").await;
    println!("{}", report.output?);
    Ok(())
}

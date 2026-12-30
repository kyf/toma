use toma::{Agent, Runtime, Scope};
use toma_mock::Echo;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    toma::init_logging_from_env()?;
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [command, path, input] = args.as_slice() else {
        return Err("usage: toma run <agent.toml> <input>".into());
    };
    if command != "run" {
        return Err("expected run".into());
    }
    let agent = Agent::from_toml(&std::fs::read_to_string(path)?)?;
    let scope = Scope::new("local", "cli", "once")?;
    let report = Runtime::new(Echo).run(&agent, &scope, input).await;
    println!("{}", report.output?);
    Ok(())
}

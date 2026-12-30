use tokio::sync::mpsc;
use toma::{Agent, Cancellation, Preview, Result, Runtime, Scope};
use toma_mock::Echo;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    toma::init_logging_from_env()?;
    let runtime = Runtime::new(Echo);
    let agent = Agent::builder("stream").build()?;
    let scope = Scope::new("demo", "viewer", "one")?;
    let cancel = Cancellation::default();
    let (tx, mut rx) = mpsc::channel::<Preview>(1);
    let consume = async {
        while let Some(chunk) = rx.recv().await {
            println!("preview #{} ({} bytes)", chunk.sequence, chunk.bytes);
        }
    };
    let (report, ()) = tokio::join!(
        runtime.run_stream(&agent, &scope, "Hello streaming Toma", &cancel, tx),
        consume
    );
    println!("accepted {}", report.output?);
    Ok(())
}

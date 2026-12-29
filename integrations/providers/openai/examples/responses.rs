//! Paid, synthetic live probe. Never called by the offline checks.
use toma::{Agent, Cancellation, Error, Runtime, Scope};
use toma_openai::Responses;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().nth(1).as_deref() != Some("--live") {
        return Err("pass --live to send two synthetic requests that may incur charges".into());
    }
    let provider = Responses::new(
        std::env::var("OPENAI_MODEL")?,
        std::env::var("OPENAI_API_KEY")?,
        256,
    )?;
    let runtime = Runtime::new(provider);
    let agent = Agent::builder("probe")
        .instructions("Return exactly the text TOMA_OK. No punctuation.")
        .build()?;
    let scope = Scope::new("probe", "operator", "synthetic")?;
    let prompt = "Run the connectivity check.";
    let plain = runtime.run(&agent, &scope, prompt).await.output?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let collect = tokio::spawn(async move {
        let mut preview = String::new();
        while let Some(toma::Preview {
            text: Some(text), ..
        }) = rx.recv().await
        {
            preview.push_str(&text);
        }
        preview
    });
    let streamed = runtime
        .run_stream(&agent, &scope, prompt, &Cancellation::default(), tx)
        .await
        .output?;
    if plain != "TOMA_OK" || streamed != plain || collect.await? != "TOMA_OK" {
        return Err(Error::InvalidOutput.into());
    }
    println!("responses text=ok stream=ok");
    Ok(())
}

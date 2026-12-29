//! Beijing Ark Responses connectivity probe. Never uses the OpenAI credential or defaults.
use toma::{Agent, Error, Runtime, Scope};
use toma_openai::{
    Responses,
    ark::{Ark, BEIJING},
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().skip(1).ne(["--live"]) {
        return Err("pass --live to send a synthetic Ark request that may incur charges".into());
    }
    let provider = Responses::new(
        std::env::var("ARK_MODEL").map_err(|_| "invalid ARK_MODEL")?,
        std::env::var("ARK_API_KEY").map_err(|_| "invalid ARK_API_KEY")?,
        1024,
    )?
    .with_base_url(BEIJING)?
    .ark(Ark::default());
    let agent = Agent::builder("ark-check").build()?;
    let scope = Scope::new("probe", "operator", "synthetic")?;
    let result = Runtime::new(provider)
        .run(&agent, &scope, "Return exactly TOMA_OK. No punctuation.")
        .await
        .output?;
    if result != "TOMA_OK" {
        return Err(Error::InvalidOutput.into());
    }
    println!("ark responses text=ok");
    Ok(())
}

//! Run exactly one synthetic check. Never reads files, logs output, or dispatches tools.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use toma::{
    ContentPart, DeltaSink, Error, ImageDetail, MediaSource, ModelProvider, ModelRequest,
    ModelState, ModelTurn, Reply, Result, StreamEnd, ToolSpec, Turn, async_trait,
};
use toma_openai::{
    Continuation, OpenAi, Responses,
    ark::{Ark, BEIJING},
};

// 128 x 128 solid red PNG generated from constant RGB bytes.
const RED: &str = "iVBORw0KGgoAAAANSUhEUgAAAIAAAACACAIAAABMXPacAAAAxElEQVR42u3RMQ0AAAjAsPk3DTLgaDIFa1M6zAIAAAQAgAAAEAAAAgBAAAAIAAABACAAAAQAgAAAEAAAAgBAAAAIAAABACAAAAQAgAAAEAAAAgBAAAAIAAABACAAAAQAgAAAEAAAAgBAAAAIAAABAADAAgAABACAAAAQAAACAEAAAAgAAAEAIAAABACAAAAQAAACAEAAAAgAAAEAIAAABACAAAAQAAACAEAAAAgAAAEAIAAABACAAAAQAAACAEAAAAjAixYgaMOy89oM6gAAAABJRU5ErkJggg==";

#[derive(Default)]
struct Preview(String);

#[async_trait]
impl DeltaSink for Preview {
    async fn push(&mut self, delta: &str) -> Result<()> {
        self.0.push_str(delta);
        Ok(())
    }
}

fn request<'a>(history: &'a [Turn], tools: &'a [ToolSpec]) -> ModelRequest<'a> {
    ModelRequest {
        instructions: "Return only the requested token, without punctuation.",
        history,
        tools,
    }
}

async fn two_turns(p: Responses, stored: bool) -> Result<bool> {
    let mut state = ModelState::default();
    let mut turns = vec![];
    let mut tools = vec![];
    if stored {
        turns.push(Turn::User(
            "Remember the code LIME_57. Reply exactly OK.".into(),
        ));
    } else {
        turns.push(Turn::User(
            "Call lookup exactly once with no arguments. Return the code from its result.".into(),
        ));
        tools.push(ToolSpec {
            name: "lookup".into(),
            description: "Get the code".into(),
            input_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
        });
    }
    let p = p.continuation(if stored {
        Continuation::PreviousResponse
    } else {
        Continuation::Replay
    });
    let first = p.generate_in(request(&turns, &tools), &mut state).await?;
    match first {
        ModelTurn::Single(Reply::Final(s)) if stored && s == "OK" => {
            turns.push(Turn::Assistant(Reply::Final(s)));
            turns.push(Turn::User("What was the code?".into()));
        }
        ModelTurn::Single(Reply::Call(call))
            if !stored && call.name == "lookup" && call.arguments == json!({}) =>
        {
            let call_id = call.id.clone();
            turns.push(Turn::Assistant(Reply::Call(call)));
            turns.push(Turn::ToolResult {
                call_id,
                output: json!({"code":"LIME_57"}),
            });
        }
        _ => return Err(Error::InvalidOutput),
    }
    Ok(p.generate_in(request(&turns, &tools), &mut state).await?
        == ModelTurn::Single(Reply::Final(json!("LIME_57"))))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [flag, vendor, case] = args.as_slice() else {
        return Err("paid probe: --live openai|ark chat|stream|image|tools|stored (stored authorizes remote storage)".into());
    };
    if flag != "--live"
        || !matches!(vendor.as_str(), "openai" | "ark")
        || !matches!(
            case.as_str(),
            "chat" | "stream" | "image" | "tools" | "stored"
        )
    {
        return Err("invalid probe arguments".into());
    }
    let prefix = vendor.to_ascii_uppercase();
    let model = std::env::var(format!("{prefix}_MODEL")).map_err(|_| "missing model")?;
    let key = std::env::var(format!("{prefix}_API_KEY")).map_err(|_| "missing API key")?;
    let mut chat = OpenAi::new(&model, &key)?.max_completion_tokens(2048)?;
    let mut p = Responses::new(&model, &key, 2048)?;
    if vendor == "ark" {
        chat = chat.with_base_url(BEIJING)?.ark(Ark::default());
        p = p.with_base_url(BEIJING)?.ark(Ark::default());
    }
    let text = [Turn::User("Reply exactly TOMA_OK.".into())];
    let ok = match case.as_str() {
        "chat" => chat.generate(request(&text, &[])).await? == Reply::Final(json!("TOMA_OK")),
        "stream" => {
            let mut preview = Preview::default();
            p.stream(request(&text, &[]), &mut preview).await? == StreamEnd::Text
                && preview.0 == "TOMA_OK"
        }
        "image" => {
            let turns = [Turn::UserParts(vec![
                ContentPart::Text(
                    "What color fills the square? Use one uppercase English word.".into(),
                ),
                ContentPart::Image {
                    source: MediaSource::Bytes {
                        mime: "image/png".into(),
                        data: STANDARD.decode(RED)?,
                    },
                    detail: ImageDetail::Auto,
                },
            ])];
            p.generate(request(&turns, &[])).await? == Reply::Final(json!("RED"))
        }
        _ => two_turns(p, case == "stored").await?,
    };
    if !ok {
        return Err(Error::InvalidOutput.into());
    }
    println!("{vendor} {case}=ok");
    Ok(())
}

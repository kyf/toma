//! Incremental Chat Completions SSE decoder. Keep byte framing separate from
//! UTF-8/JSON parsing so a transport read can split any code point or CRLF.
use serde_json::Value;
use toma_core::{Error, Result, ToolCall};
use toma_model::{DeltaSink, StreamEnd};

const MAX_WIRE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
struct Function {
    name: String,
    id: String,
    arguments: String,
}
impl Function {
    fn start(call: &Value) -> Result<Self> {
        let name = required(&call["function"]["name"])?;
        if call["type"] != "function" || !super::function_name(name) {
            return Err(Error::Protocol);
        }
        Ok(Self {
            name: name.into(),
            id: required(&call["id"])?.into(),
            arguments: String::new(),
        })
    }
    fn finish(self) -> Result<ToolCall> {
        let arguments: Value = toma_core::parse_unique_json::<true>(self.arguments.as_bytes())
            .map_err(|_| Error::Protocol)?;
        if !arguments.is_object() {
            return Err(Error::Protocol);
        }
        Ok(ToolCall {
            name: self.name,
            id: self.id,
            arguments,
        })
    }
}
fn required(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Error::Protocol)
}

#[derive(Default)]
struct Completion {
    usage: Option<toma_core::TokenUsage>,
    has_text: bool,
    has_reasoning: bool,
    call: Option<Function>,
    end: Option<StreamEnd>,
}
impl Completion {
    async fn update(&mut self, frame: &str, sink: &mut dyn DeltaSink) -> Result<()> {
        let chunk: Value =
            toma_core::parse_unique_json::<true>(frame.as_bytes()).map_err(|_| Error::Protocol)?;
        if chunk.get("error").is_some() {
            return Err(Error::Model);
        }
        let usage = super::usage::parse(&chunk["usage"], true)?;
        if self.end.is_some() {
            if self.usage.is_none()
                && usage.is_some()
                && chunk["choices"].as_array().is_some_and(Vec::is_empty)
            {
                self.usage = usage;
                return Ok(());
            }
            return Err(Error::Protocol);
        }
        let [choice] = chunk["choices"]
            .as_array()
            .ok_or(Error::Protocol)?
            .as_slice()
        else {
            return Err(Error::Protocol);
        };
        if usage.is_some() && choice["finish_reason"].is_null() {
            return Err(Error::Protocol);
        }
        self.usage = usage;
        let delta = &choice["delta"];
        if choice["index"] != 0
            || !delta.is_object()
            || (!delta["role"].is_null() && delta["role"] != "assistant")
            || !delta["refusal"].is_null()
            || !delta["audio"].is_null()
            || !delta["function_call"].is_null()
        {
            return Err(Error::Protocol);
        }

        self.has_reasoning |= super::has_reasoning(delta);
        if self.has_reasoning && (self.call.is_some() || !delta["tool_calls"].is_null()) {
            return Err(Error::UnsupportedModel);
        }
        if !delta["content"].is_null() {
            let text = delta["content"].as_str().ok_or(Error::Protocol)?;
            if !text.is_empty() {
                if self.call.is_some() || !delta["tool_calls"].is_null() {
                    return Err(Error::Protocol);
                }
                sink.push(text).await?;
                self.has_text = true;
            }
        }
        if !delta["tool_calls"].is_null() {
            let [fragment] = delta["tool_calls"]
                .as_array()
                .ok_or(Error::Protocol)?
                .as_slice()
            else {
                return Err(Error::Protocol);
            };
            if self.has_text || fragment["index"] != 0 || !fragment["function"].is_object() {
                return Err(Error::Protocol);
            }
            let call = match &mut self.call {
                Some(call) => {
                    if !fragment["id"].is_null()
                        || !fragment["function"]["name"].is_null()
                        || (!fragment["type"].is_null() && fragment["type"] != "function")
                    {
                        return Err(Error::Protocol);
                    }
                    call
                }
                None => self.call.insert(Function::start(fragment)?),
            };
            let args = &fragment["function"]["arguments"];
            if !args.is_null() {
                call.arguments
                    .push_str(args.as_str().ok_or(Error::Protocol)?);
            }
        }
        if !choice["finish_reason"].is_null() {
            self.end = Some(match choice["finish_reason"].as_str() {
                Some("stop") if self.has_text && self.call.is_none() => StreamEnd::Text,
                Some("tool_calls") if !self.has_text => {
                    StreamEnd::Tool(self.call.take().ok_or(Error::Protocol)?.finish()?)
                }
                _ => return Err(Error::Protocol),
            });
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Decoder {
    received: usize,
    line: Vec<u8>,
    previous_cr: bool,
    data: String,
    state: Completion,
}

impl Decoder {
    pub(crate) fn usage(&self) -> Option<toma_core::TokenUsage> {
        self.state.usage
    }
    pub(crate) async fn feed(
        &mut self,
        bytes: &[u8],
        sink: &mut dyn DeltaSink,
    ) -> Result<Option<StreamEnd>> {
        self.received = self.received.saturating_add(bytes.len());
        if self.received > MAX_WIRE_BYTES {
            return Err(Error::StreamLimit);
        }
        for &b in bytes {
            if b == b'\n' && self.previous_cr {
                self.previous_cr = false;
                continue;
            }
            self.previous_cr = b == b'\r';
            if !matches!(b, b'\r' | b'\n') {
                self.line.push(b);
                continue;
            }
            let line = std::str::from_utf8(&self.line).map_err(|_| Error::Protocol)?;
            if let Some(value) = line.strip_prefix("data:") {
                self.data.push_str(value.strip_prefix(' ').unwrap_or(value));
                self.data.push('\n');
            } else if line.is_empty() && !self.data.is_empty() {
                self.data.pop();
                if self.data == "[DONE]" {
                    return self.state.end.take().map(Some).ok_or(Error::Protocol);
                }
                self.state.update(&self.data, sink).await?;
                self.data.clear();
            }
            self.line.clear();
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use serde_json::json;

    #[derive(Default)]
    struct Buffer(String);
    #[async_trait]
    impl DeltaSink for Buffer {
        async fn push(&mut self, text: &str) -> Result<()> {
            self.0.push_str(text);
            Ok(())
        }
    }
    fn frame(delta: Value, finish: Value) -> String {
        format!(
            "data: {}\r\n\r\n",
            json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
        )
    }
    const DONE: &str = "data: [DONE]\n\n";
    #[tokio::test]
    async fn arbitrary_splits_and_unicode() {
        let data = format!(
            ": ping\r\n\r\n{}{}{}{DONE}",
            frame(json!({"role":"assistant","content":"你好"}), Value::Null),
            frame(json!({"content":"!"}), Value::Null),
            frame(json!({}), json!("stop"))
        );
        for length in [1, 2, 3, 7, 128, data.len()] {
            let mut stream = Decoder::default();
            let mut sink = Buffer::default();
            let mut end = None;
            for part in data.as_bytes().chunks(length) {
                end = stream.feed(part, &mut sink).await.unwrap();
            }
            assert_eq!(end, Some(StreamEnd::Text));
            assert_eq!(sink.0, "你好!");
        }
    }

    #[tokio::test]
    async fn function_fragments_are_hidden_and_committed_only_at_done() {
        let first = frame(
            json!({"tool_calls":[{"index":0,"id":"t1","type":"function","function":{"name":"f","arguments":"{\"id\":"}}]}),
            Value::Null,
        );
        let last = frame(
            json!({"tool_calls":[{"index":0,"function":{"arguments":"42}"}}]}),
            json!("tool_calls"),
        );
        let mut stream = Decoder::default();
        let mut sink = Buffer::default();
        for part in [first, last] {
            assert_eq!(stream.feed(part.as_bytes(), &mut sink).await.unwrap(), None);
        }
        assert_eq!(
            stream.feed(DONE.as_bytes(), &mut sink).await.unwrap(),
            Some(StreamEnd::Tool(ToolCall {
                id: "t1".into(),
                name: "f".into(),
                arguments: json!({"id":42})
            }))
        );
        assert!(sink.0.is_empty());
    }
    #[tokio::test]
    async fn reasoning_cannot_be_silently_discarded_before_dispatch() {
        let call =
            json!({"index":0,"type":"function","id":"c","function":{"name":"f","arguments":"{}"}});
        let message = json!({"role":"assistant","reasoning_content":"private","tool_calls":[call]});
        assert_eq!(
            crate::decode(json!({"choices":[{"finish_reason":"tool_calls","message":message}]})),
            Err(Error::UnsupportedModel)
        );
        let wire = frame(json!({"reasoning_content":"private"}), Value::Null)
            + &frame(json!({"tool_calls":[call]}), json!("tool_calls"))
            + DONE;
        let mut preview = Buffer::default();
        assert_eq!(
            Decoder::default().feed(wire.as_bytes(), &mut preview).await,
            Err(Error::UnsupportedModel)
        );
        assert!(preview.0.is_empty());
    }
    #[tokio::test]
    async fn invalid_or_partial_data_cannot_complete() {
        let partial = frame(json!({"content":"partial"}), Value::Null);
        for wire in [
            DONE.into(),
            format!("{partial}{DONE}"),
            frame(json!({"content":"partial"}), json!("length")),
            frame(json!({"refusal":"blocked"}), json!("stop")),
            frame(json!({"tool_calls":[{"index":0},{"index":1}]}), Value::Null),
            frame(
                json!({"tool_calls":[{"index":0,"type":"function","id":"c","function":{"name":"f","arguments":"{"}}]}),
                json!("tool_calls"),
            ),
            format!(
                "{}{}",
                frame(json!({"content":"ok"}), json!("stop")),
                partial
            ),
            "data: broken\n\n".into(),
        ] {
            assert_eq!(
                Decoder::default()
                    .feed(wire.as_bytes(), &mut Buffer::default())
                    .await,
                Err(Error::Protocol)
            );
        }
    }
    #[tokio::test]
    async fn aborts_oversized_wire_payload() {
        assert_eq!(
            Decoder::default()
                .feed(&vec![0; MAX_WIRE_BYTES + 1], &mut Buffer::default())
                .await,
            Err(Error::StreamLimit)
        );
    }
}

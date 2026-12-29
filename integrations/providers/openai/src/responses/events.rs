use super::*;
use std::collections::HashMap;

/// Only completed, cross-checked items may become runtime actions.
#[derive(Default)]
pub(super) struct Decoder {
    bytes: usize,
    line: Vec<u8>,
    data: Vec<u8>,
    text: String,
    arguments: HashMap<u64, String>,
    response_id: Option<String>,
    sequence: Option<u64>,
}

impl Decoder {
    pub(super) async fn feed(
        &mut self,
        chunk: &[u8],
        batch: bool,
        sink: &mut dyn DeltaSink,
    ) -> Result<Option<ModelTurn<StreamEnd>>> {
        self.bytes = self.bytes.saturating_add(chunk.len());
        if self.bytes > LIMIT {
            return Err(Error::StreamLimit);
        }
        for &b in chunk {
            if b != b'\n' {
                self.line.push(b);
                continue;
            }
            if self.line.last() == Some(&b'\r') {
                self.line.pop();
            }
            if let Some(data) = self.line.strip_prefix(b"data:") {
                self.data
                    .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
                self.data.push(b'\n');
            } else if self.line.is_empty() && !self.data.is_empty() {
                let event = parse(&self.data)?;
                self.data.clear();
                if let Some(end) = self.handle(event, batch, sink).await? {
                    return Ok(Some(end));
                }
            }
            self.line.clear();
        }
        Ok(None)
    }

    async fn handle(
        &mut self,
        event: Value,
        batch: bool,
        sink: &mut dyn DeltaSink,
    ) -> Result<Option<ModelTurn<StreamEnd>>> {
        let seq = event["sequence_number"].as_u64().ok_or(Error::Protocol)?;
        if self.sequence.is_some_and(|last| seq <= last) {
            return Err(Error::Protocol);
        }
        self.sequence = Some(seq);
        let kind = required(&event["type"])?;
        if self.response_id.is_none() && kind != "response.created" {
            return Err(Error::Protocol);
        }
        match kind {
            "response.created" if self.response_id.is_none() => {
                self.response_id = Some(required(&event["response"]["id"])?.into())
            }
            "response.output_text.delta" => {
                let s = event["delta"].as_str().ok_or(Error::Protocol)?;
                if !self.arguments.is_empty() {
                    return Err(Error::Protocol);
                }
                self.text.push_str(s);
                sink.push(s).await?;
            }
            "response.function_call_arguments.delta" => {
                let index = event["output_index"]
                    .as_u64()
                    .filter(|i| *i < 32)
                    .ok_or(Error::Protocol)?;
                if !self.text.is_empty() {
                    return Err(Error::Protocol);
                }
                self.arguments
                    .entry(index)
                    .or_default()
                    .push_str(event["delta"].as_str().ok_or(Error::Protocol)?);
            }
            "response.completed" => {
                let resp = &event["response"];
                if resp["id"].as_str() != self.response_id.as_deref() {
                    return Err(Error::Protocol);
                }
                let turn = output(resp, batch)?;
                for (index, args) in &self.arguments {
                    if resp["output"][*index as usize]["arguments"] != args.as_str() {
                        return Err(Error::Protocol);
                    }
                }
                return match turn {
                    ModelTurn::Single(Reply::Final(v))
                        if v == self.text && self.arguments.is_empty() =>
                    {
                        Ok(Some(ModelTurn::Single(StreamEnd::Text)))
                    }
                    ModelTurn::Single(Reply::Call(c))
                        if self.text.is_empty() && self.arguments.len() == 1 =>
                    {
                        Ok(Some(ModelTurn::Single(StreamEnd::Tool(c))))
                    }
                    ModelTurn::Batch(calls)
                        if self.text.is_empty() && self.arguments.len() == calls.len() =>
                    {
                        Ok(Some(ModelTurn::Batch(calls)))
                    }
                    _ => Err(Error::Protocol),
                };
            }
            "response.in_progress"
            | "response.content_part.added"
            | "response.content_part.done"
            | "response.output_item.added"
            | "response.output_item.done"
            | "response.output_text.done"
            | "response.function_call_arguments.done" => (),
            _ => return Err(Error::Protocol),
        }
        Ok(None)
    }
}

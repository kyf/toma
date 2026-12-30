use super::*;
use std::collections::HashMap;

/// Only completed, cross-checked items may become runtime actions.
#[derive(Default)]
pub(super) struct Decoder {
    bytes: usize,
    line: Vec<u8>,
    data: Vec<u8>,
    text: String,
    functions: HashMap<u64, Function>,
    message: Option<(u64, String)>,
    response_id: Option<String>,
    sequence: Option<u64>,
    continuing: bool,
    terminal: Option<Value>,
    usage: Option<toma_core::TokenUsage>,
    commentary: HashMap<u64, String>,
}

struct Function {
    item_id: String,
    name: String,
    call_id: String,
    arguments: String,
}

fn index(event: &Value) -> Result<u64> {
    event["output_index"]
        .as_u64()
        .filter(|i| *i < 32)
        .ok_or(Error::Protocol)
}

impl Decoder {
    pub(super) fn new(continuing: bool) -> Self {
        Self {
            continuing,
            ..Self::default()
        }
    }
    pub(super) fn usage(&self) -> Option<toma_core::TokenUsage> {
        self.usage
    }
    pub(super) fn terminal(&self) -> Option<&Value> {
        self.terminal.as_ref()
    }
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
            "response.output_item.added" => {
                let item = &event["item"];
                let i = index(&event)?;
                let id = required(&item["id"])?;
                match item["type"].as_str() {
                    Some("function_call")
                        if self.message.is_none() && !self.functions.contains_key(&i) =>
                    {
                        if self.functions.values().any(|f| f.item_id == id)
                            || item["arguments"] != ""
                        {
                            return Err(Error::Protocol);
                        }
                        self.functions.insert(
                            i,
                            Function {
                                item_id: id.into(),
                                name: required(&item["name"])?.into(),
                                call_id: required(&item["call_id"])?.into(),
                                arguments: String::new(),
                            },
                        );
                    }
                    Some("message") if self.continuing && item["phase"] == "commentary" => {
                        if self.commentary.insert(i, id.into()).is_some() {
                            return Err(Error::Protocol);
                        }
                    }
                    Some("message") if self.message.is_none() && self.functions.is_empty() => {
                        self.message = Some((i, id.into()));
                    }
                    Some("reasoning") => (),
                    _ => return Err(Error::Protocol),
                }
            }
            "response.output_text.delta" => {
                if let Some(id) = self.commentary.get(&index(&event)?) {
                    if event["item_id"] != id.as_str() {
                        return Err(Error::Protocol);
                    }
                    return Ok(None);
                }
                let (i, id) = self.message.as_ref().ok_or(Error::Protocol)?;
                if index(&event)? != *i
                    || event["item_id"] != id.as_str()
                    || event["content_index"] != 0
                {
                    return Err(Error::Protocol);
                }
                let s = event["delta"].as_str().ok_or(Error::Protocol)?;
                self.text.push_str(s);
                sink.push(s).await?;
            }
            "response.function_call_arguments.delta" => {
                let f = self
                    .functions
                    .get_mut(&index(&event)?)
                    .ok_or(Error::Protocol)?;
                if event["item_id"] != f.item_id {
                    return Err(Error::Protocol);
                }
                f.arguments
                    .push_str(event["delta"].as_str().ok_or(Error::Protocol)?);
            }
            "response.completed" => {
                let resp = &event["response"];
                if resp["id"].as_str() != self.response_id.as_deref() {
                    return Err(Error::Protocol);
                }
                let turn = checked_output(resp, batch, self.continuing)?;
                self.usage = crate::usage::parse(&resp["usage"], false)?;
                for (i, id) in &self.commentary {
                    let item = &resp["output"][*i as usize];
                    if item["id"] != id.as_str() || item["phase"] != "commentary" {
                        return Err(Error::Protocol);
                    }
                }
                if self.continuing {
                    self.terminal = Some(resp.clone());
                }
                if let Some((i, id)) = &self.message
                    && resp["output"][*i as usize]["id"] != id.as_str()
                {
                    return Err(Error::Protocol);
                }
                for (i, f) in &self.functions {
                    let item = &resp["output"][*i as usize];
                    if item["id"] != f.item_id
                        || item["name"] != f.name
                        || item["call_id"] != f.call_id
                        || item["arguments"] != f.arguments
                    {
                        return Err(Error::Protocol);
                    }
                }
                return match turn {
                    ModelTurn::Single(Reply::Final(v))
                        if v == self.text && self.functions.is_empty() =>
                    {
                        Ok(Some(ModelTurn::Single(StreamEnd::Text)))
                    }
                    ModelTurn::Single(Reply::Call(c))
                        if self.text.is_empty() && self.functions.len() == 1 =>
                    {
                        Ok(Some(ModelTurn::Single(StreamEnd::Tool(c))))
                    }
                    ModelTurn::Batch(calls)
                        if self.text.is_empty() && self.functions.len() == calls.len() =>
                    {
                        Ok(Some(ModelTurn::Batch(calls)))
                    }
                    _ => Err(Error::Protocol),
                };
            }
            "response.reasoning_summary_part.added"
            | "response.reasoning_summary_part.done"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_text.delta"
            | "response.reasoning_text.done"
            | "response.output_text.annotation.added"
            | "response.in_progress"
            | "response.content_part.added"
            | "response.content_part.done"
            | "response.output_item.done"
            | "response.output_text.done"
            | "response.function_call_arguments.done" => (),
            _ => return Err(Error::Protocol),
        }
        Ok(None)
    }
}

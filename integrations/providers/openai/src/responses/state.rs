//! Continuations are scoped to one provider instance and one host-owned session.
use super::*;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Continuation {
    /// Replay only Toma's visible turns. No server-side response storage.
    #[default]
    Stateless,
    /// Preserve complete output items (including phase and opaque encrypted items).
    Replay,
    /// Explicitly authorize response storage and send deltas with previous_response_id.
    PreviousResponse,
}

enum Context {
    Stored(String),
    Items(Vec<Value>),
}

struct Cursor {
    owner: Arc<()>,
    prefix: Vec<Turn>,
    instructions: String,
    calls: Vec<ToolCall>,
    context: Context,
}

impl Cursor {
    fn delta<'a>(&self, history: &'a [Turn]) -> Result<Option<&'a [Turn]>> {
        // Trimming, output transformation and hidden tool history break lineage.
        // Rebuild a fresh request for a new user turn, never guess at tool results.
        if self.calls.is_empty() {
            return Ok(history
                .strip_prefix(self.prefix.as_slice())
                .filter(|tail| matches!(tail, [Turn::User(_) | Turn::UserParts(_)])));
        }
        let tail = history
            .strip_prefix(self.prefix.as_slice())
            .ok_or(Error::InvalidTransition)?;
        if tail.len() != self.calls.len() * 2 {
            return Err(Error::InvalidTransition);
        }
        for (pair, call) in tail.as_chunks::<2>().0.iter().zip(&self.calls) {
            if !matches!(pair,[Turn::Assistant(Reply::Call(c)),Turn::ToolResult{call_id,..}] if c==call && call_id==&call.id)
            {
                return Err(Error::InvalidTransition);
            }
        }
        Ok(Some(tail))
    }
}

impl Responses {
    pub(super) fn body(
        &self,
        req: &ModelRequest<'_>,
        stream: bool,
        state: &ModelState,
    ) -> Result<Value> {
        let mut body = self.plan(req, stream, state)?;
        if let Some(ark) = self.transport.ark {
            ark.responses(&mut body, self.mode)?;
        }
        Ok(body)
    }
    fn plan(&self, req: &ModelRequest<'_>, stream: bool, state: &ModelState) -> Result<Value> {
        let mut body = encode_for(
            &self.transport.model,
            self.max_output_tokens().ok_or(Error::UnsupportedModel)?,
            ModelRequest {
                instructions: req.instructions,
                history: req.history,
                tools: req.tools,
            },
            stream,
            self.batch,
            self.transport.ark.is_some(),
        )?;
        self.transport.options.apply(&mut body);
        if self.strict
            && let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut)
        {
            for tool in tools {
                tool["strict"] = true.into();
            }
        }
        match self.mode {
            Continuation::Stateless => return Ok(body),
            Continuation::PreviousResponse => body["store"] = true.into(),
            Continuation::Replay => body["include"] = json!(["reasoning.encrypted_content"]),
        }
        let Some(cursor) = state.get::<Cursor>() else {
            return Ok(body);
        };
        if self.transport.ark.is_some_and(|a| a.cached()) && req.instructions != cursor.instructions
        {
            return Err(Error::InvalidTransition);
        }
        if !Arc::ptr_eq(&cursor.owner, &self.owner) {
            return Err(Error::InvalidTransition);
        }
        if let Some(delta) = cursor.delta(req.history)? {
            let input = body["input"].as_array_mut().ok_or(Error::Protocol)?;
            let mut next = input.split_off(input.len() - delta.len());
            // Function calls already exist on the server or in the replayed output.
            next.retain(|v| v["type"] != "function_call");
            match &cursor.context {
                Context::Stored(id) => {
                    *input = next;
                    body["previous_response_id"] = id.clone().into();
                }
                Context::Items(items) => {
                    input.clone_from(items);
                    input.append(&mut next);
                }
            }
        }
        Ok(body)
    }

    pub(super) fn advance(
        &self,
        state: &mut ModelState,
        req: &ModelRequest<'_>,
        body: Value,
        resp: &Value,
        turn: &ModelTurn<Reply>,
    ) -> Result<()> {
        if self.mode == Continuation::Stateless {
            return Ok(());
        }
        let mut prefix = req.history.to_vec();
        let calls = match turn {
            ModelTurn::Single(Reply::Final(text)) => {
                prefix.push(Turn::Assistant(Reply::Final(text.clone())));
                vec![]
            }
            ModelTurn::Single(Reply::Call(c)) => vec![c.clone()],
            ModelTurn::Batch(calls) => calls.clone(),
        };
        let context = match self.mode {
            Continuation::PreviousResponse => {
                if resp["store"] == false {
                    return Err(Error::UnsupportedModel);
                }
                let id = required(&resp["id"])?;
                if body["previous_response_id"] == id {
                    return Err(Error::Protocol);
                }
                Context::Stored(id.to_owned())
            }
            Continuation::Replay => {
                let output = resp["output"].as_array().ok_or(Error::Protocol)?;
                for item in output {
                    if item["type"] == "reasoning"
                        && (required(&item["encrypted_content"]).is_err()
                            || required(&item["id"]).is_err())
                    {
                        return Err(Error::UnsupportedModel);
                    }
                }
                let mut items = body["input"].as_array().ok_or(Error::Protocol)?.clone();
                items.extend_from_slice(output);
                Context::Items(items)
            }
            Continuation::Stateless => unreachable!(),
        };
        state.replace(Cursor {
            owner: self.owner.clone(),
            instructions: req.instructions.to_owned(),
            prefix,
            calls,
            context,
        });
        Ok(())
    }
}

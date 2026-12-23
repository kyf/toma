//! Budget the compact UTF-8 JSON tuple (instructions, tools, turns).
//! This is a provider-independent byte limit, not a token estimate.
use std::io::{self, Write};
use toma_core::{Error, Reply, Result, ToolSpec, Turn};

#[derive(Default)]
struct Counter(usize);

impl Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn size<T: serde::Serialize>(value: T) -> Result<usize> {
    let mut count = Counter::default();
    serde_json::to_writer(&mut count, &value).map_err(|_| Error::Protocol)?;
    Ok(count.0)
}

pub struct Window<'a> {
    pub turns: &'a [Turn],
    pub dropped_pairs: usize,
    pub bytes: usize,
}

/// Keep the entire current exchange, including all tool calls and results.
/// Prior successful user/answer pairs form a contiguous suffix selected newest first.
pub fn fit<'a>(
    instructions: &str,
    tools: &[ToolSpec],
    history: &'a [Turn],
    limit: usize,
) -> Result<Window<'a>> {
    let mut start = history
        .iter()
        .rposition(|turn| matches!(turn, Turn::User(_)))
        .ok_or(Error::Protocol)?;
    let (current, remainder) = history[start + 1..].as_chunks::<2>();
    for pair in current {
        match pair {
            [
                Turn::Assistant(Reply::Call(call)),
                Turn::ToolResult { call_id, .. },
            ] if call.id == *call_id && !call_id.trim().is_empty() => {}
            _ => return Err(Error::Protocol),
        }
    }
    if !remainder.is_empty() || !start.is_multiple_of(2) {
        return Err(Error::Protocol);
    }
    let mut bytes = size((instructions, tools, &history[start..]))?;
    if bytes > limit {
        return Err(Error::ContextLimit);
    }
    while start > 0 {
        let pair = &history[start - 2..start];
        if !matches!(pair, [Turn::User(_), Turn::Assistant(Reply::Final(_))]) {
            return Err(Error::Protocol);
        }
        // Prepending [a,b] inserts a,b, into the nonempty suffix: remove
        // the two brackets, then add one comma before the existing items.
        let candidate = bytes.saturating_add(size(pair)? - 1);
        if candidate > limit {
            break;
        }
        bytes = candidate;
        start -= 2;
    }
    Ok(Window {
        turns: &history[start..],
        dropped_pairs: start / 2,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use toma_core::ToolCall;

    #[test]
    fn exact_limit_includes_unicode_escaping_and_schemas() {
        let history = [
            Turn::User("旧".into()),
            Turn::Assistant(Reply::Final(json!("回答"))),
            Turn::User("new".into()),
            Turn::Assistant(Reply::Final(json!({"value":"\n"}))),
            Turn::User("now".into()),
        ];
        let tools = [ToolSpec {
            name: "t".into(),
            description: "测试".into(),
            input_schema: json!({"type":"object"}),
        }];
        let bytes = |start: usize| {
            serde_json::to_vec(&("规则", &tools, &history[start..]))
                .unwrap()
                .len()
        };
        for index in [0, 2, 4] {
            let got = fit("规则", &tools, &history, bytes(index)).unwrap();
            assert_eq!(got.bytes, bytes(index));
            assert_eq!(got.dropped_pairs, index / 2);
            assert_eq!(got.turns, &history[index..]);
        }
        assert_eq!(
            fit("规则", &tools, &history, bytes(2) - 1).unwrap().turns,
            &history[4..]
        );
        assert!(matches!(
            fit("规则", &tools, &history, bytes(4) - 1),
            Err(Error::ContextLimit)
        ));
    }
    #[test]
    fn never_cuts_a_tool_exchange() {
        let mut turns = [
            Turn::User("task".into()),
            Turn::Assistant(Reply::Call(ToolCall {
                id: "one".into(),
                name: "q".into(),
                arguments: json!({}),
            })),
            Turn::ToolResult {
                call_id: "one".into(),
                output: json!("rows"),
            },
        ];
        let bytes = fit("", &[], &turns, usize::MAX).unwrap().bytes;
        assert!(matches!(
            fit("", &[], &turns, bytes - 1),
            Err(Error::ContextLimit)
        ));
        assert!(matches!(
            fit("", &[], &turns[..2], bytes),
            Err(Error::Protocol)
        ));
        turns[2] = Turn::ToolResult {
            call_id: "other".into(),
            output: json!(null),
        };
        assert!(matches!(fit("", &[], &turns, bytes), Err(Error::Protocol)));
    }
}

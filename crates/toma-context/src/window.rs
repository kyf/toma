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

pub(super) fn size<T: serde::Serialize>(value: T) -> Result<usize> {
    let mut count = Counter::default();
    serde_json::to_writer(&mut count, &value).map_err(|_| Error::Protocol)?;
    Ok(count.0)
}

pub struct Window<'a> {
    pub turns: &'a [Turn],
    pub dropped_pairs: usize,
    pub bytes: usize,
}

fn user(turn: &Turn) -> bool {
    matches!(turn, Turn::User(_) | Turn::UserParts(_))
}

pub use toma_core::validate_tool_steps;

/// Exclusive offsets of complete exchanges. Never split a call from its output.
pub fn exchange_ends(history: &[Turn]) -> Result<Vec<usize>> {
    let mut ends = Vec::new();
    let mut start = 0;
    for (idx, turn) in history.iter().enumerate() {
        if matches!(turn, Turn::Assistant(Reply::Final(_))) {
            if idx <= start || !user(&history[start]) {
                return Err(Error::InvalidTransition);
            }
            validate_tool_steps(&history[start + 1..idx]).map_err(|_| Error::InvalidTransition)?;
            ends.push(idx + 1);
            start = idx + 1;
        }
    }
    if start != history.len() {
        return Err(Error::InvalidTransition);
    }
    Ok(ends)
}

/// Keep the entire current exchange and the longest suffix of complete exchanges.
pub fn fit<'a>(
    instructions: &str,
    tools: &[ToolSpec],
    history: &'a [Turn],
    limit: usize,
) -> Result<Window<'a>> {
    let mut start = history.iter().rposition(user).ok_or(Error::Protocol)?;
    validate_tool_steps(&history[start + 1..])?;
    let mut ends = exchange_ends(&history[..start]).map_err(|_| Error::Protocol)?;
    let mut bytes = size((instructions, tools, &history[start..]))?;
    if bytes > limit {
        return Err(Error::ContextLimit);
    }
    while !ends.is_empty() {
        let prev = if ends.len() == 1 {
            0
        } else {
            ends[ends.len() - 2]
        };
        // Replace the brackets around the prepended array with one comma.
        let candidate = bytes.saturating_add(size(&history[prev..start])? - 1);
        if candidate > limit {
            break;
        }
        bytes = candidate;
        start = prev;
        ends.pop();
    }
    Ok(Window {
        turns: &history[start..],
        dropped_pairs: ends.len(),
        bytes,
    })
}

/// Apply the byte cap first, then find the longest suffix within the input token cap.
/// The trusted host counts the entire request for each candidate. Counts must be
/// deterministic and nondecreasing when prepending complete historical exchanges.
pub fn fit_tokens<'a>(
    instructions: &str,
    tools: &[ToolSpec],
    history: &'a [Turn],
    byte_limit: usize,
    input_limit: usize,
    mut estimate: impl FnMut(&[Turn]) -> Result<usize>,
) -> Result<(Window<'a>, usize)> {
    let mut window = fit(instructions, tools, history, byte_limit)?;
    let count = estimate(window.turns)?;
    if count <= input_limit {
        return Ok((window, count));
    }

    let current = window
        .turns
        .iter()
        .rposition(|t| matches!(t, Turn::User(_) | Turn::UserParts(_)))
        .ok_or(Error::Protocol)?;
    if current == 0 {
        return Err(Error::ContextLimit);
    }
    // Number of additional pairs to drop. The lower bound fails and the
    // upper bound fits. Never split the current exchange or its tool calls.
    let mut low = 0;
    let starts: Vec<_> = window
        .turns
        .iter()
        .enumerate()
        .filter_map(|(i, turn)| user(turn).then_some(i))
        .collect();
    let mut high = starts.len() - 1;
    let mut best = estimate(&window.turns[current..])?;
    if best > input_limit {
        return Err(Error::ContextLimit);
    }
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        let count = estimate(&window.turns[starts[mid]..])?;
        if count <= input_limit {
            high = mid;
            best = count;
        } else {
            low = mid;
        }
    }
    window.dropped_pairs += high;
    window.turns = &window.turns[starts[high]..];
    window.bytes = size((instructions, tools, window.turns))?;
    Ok((window, best))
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

#[cfg(test)]
mod token_tests {
    use super::*;

    #[test]
    fn selects_longest_suffix_with_both_limits_in_logarithmic_probes() {
        let mut history = Vec::new();
        for index in 0..1024 {
            history.push(Turn::User(index.to_string()));
            history.push(Turn::Assistant(Reply::Final(index.into())));
        }
        history.push(Turn::User("last".into()));
        let bytes = |drop: usize| size(("规则", &[] as &[ToolSpec], &history[drop * 2..])).unwrap();
        for (byte_drop, token_drop) in [
            (0, 0),
            (0, 1),
            (1, 1),
            (13, 23),
            (511, 10),
            (23, 1023),
            (0, 1024),
        ] {
            let mut probes = 0;
            let (window, count) = fit_tokens(
                "规则",
                &[],
                &history,
                bytes(byte_drop),
                history.len() - token_drop * 2,
                |turns| {
                    probes += 1;
                    Ok(turns.len())
                },
            )
            .unwrap();
            let dropped = byte_drop.max(token_drop);
            assert!(probes <= 12);
            assert_eq!(window.dropped_pairs, dropped);
            assert_eq!(window.bytes, bytes(dropped));
            assert_eq!(window.turns, &history[2 * dropped..]);
            assert_eq!(count, window.turns.len());
        }
    }

    #[test]
    fn byte_limit_precedes_estimate_and_counter_failures_propagate() {
        let turns = [Turn::User("x".into())];
        assert!(matches!(
            fit_tokens("", &[], &turns, 1, 100, |_| panic!()),
            Err(Error::ContextLimit)
        ));
        assert!(matches!(
            fit_tokens("", &[], &turns, 100, 10, |_| Err(Error::Model)),
            Err(Error::Model)
        ));
        assert!(matches!(
            fit_tokens("", &[], &turns, 100, 10, |_| Ok(usize::MAX)),
            Err(Error::ContextLimit)
        ));
    }
}

#[cfg(test)]
mod exchange_tests {
    use super::*;
    use toma_core::ToolCall;

    fn transcript() -> Vec<Turn> {
        let mut history = vec![];
        for count in [0, 2, 1] {
            history.push(Turn::User("ask".into()));
            for i in 0..count {
                history.push(Turn::Assistant(Reply::Call(ToolCall {
                    id: i.to_string(),
                    name: "read".into(),
                    arguments: serde_json::json!({}),
                })));
                history.push(Turn::ToolResult {
                    call_id: i.to_string(),
                    output: "result".into(),
                });
            }
            history.push(Turn::Assistant(Reply::Final("ok".into())));
        }
        history
    }

    #[test]
    fn budgets_and_compaction_agree_on_variable_width_boundaries() -> Result<()> {
        let mut turns = transcript();
        assert_eq!(exchange_ends(&turns)?, [2, 8, 12]);
        assert_eq!(crate::stats(&turns)?.pairs, 3);
        turns.push(Turn::User("new".into()));
        for (i, start) in [0, 2, 8, 12].into_iter().enumerate() {
            let cap = size(("", &[] as &[ToolSpec], &turns[start..]))?;
            for (bytes, tokens) in [(cap, usize::MAX), (usize::MAX, turns.len() - start)] {
                let (w, _) = fit_tokens("", &[], &turns, bytes, tokens, |slice| Ok(slice.len()))?;
                assert_eq!(
                    (w.turns, w.dropped_pairs, w.bytes),
                    (&turns[start..], i, cap)
                );
            }
        }
        turns.pop();
        let stats = crate::compact(&mut turns, 1, 32, |prefix| {
            assert_eq!(prefix, &transcript()[..8]);
            Ok("summary".into())
        })?;
        assert_eq!(stats.pairs, 2);
        assert_eq!(&turns[2..], &transcript()[8..]);
        Ok(())
    }

    #[test]
    fn rejects_broken_or_duplicate_calls_before_trimming() {
        for id in ["bad", "0"] {
            let mut turns = transcript();
            if id == "0"
                && let Turn::Assistant(Reply::Call(call)) = &mut turns[5]
            {
                call.id = id.into();
            }
            turns[6] = Turn::ToolResult {
                call_id: id.into(),
                output: "value".into(),
            };
            assert!(crate::stats(&turns).is_err());
            turns.push(Turn::User("new".into()));
            assert!(matches!(fit("", &[], &turns, 1), Err(Error::Protocol)));
        }
    }
}

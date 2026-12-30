//! Retain only the numeric fields used by the runtime.
use serde_json::Value;
use toma_core::{Error, Result, TokenUsage};

fn optional(v: &Value) -> Result<Option<u64>> {
    if v.is_null() {
        Ok(None)
    } else {
        v.as_u64().map(Some).ok_or(Error::Protocol)
    }
}
pub(super) fn parse(v: &Value, chat: bool) -> Result<Option<TokenUsage>> {
    if v.is_null() {
        return Ok(None);
    }
    let (input, output, prompt, completion) = if chat {
        (
            "prompt_tokens",
            "completion_tokens",
            "prompt_tokens_details",
            "completion_tokens_details",
        )
    } else {
        (
            "input_tokens",
            "output_tokens",
            "input_tokens_details",
            "output_tokens_details",
        )
    };
    for key in [prompt, completion] {
        if !(v[key].is_null() || v[key].is_object()) {
            return Err(Error::Protocol);
        }
    }
    let u = TokenUsage {
        input: v[input].as_u64().ok_or(Error::Protocol)?,
        output: v[output].as_u64().ok_or(Error::Protocol)?,
        cached_input: optional(&v[prompt]["cached_tokens"])?,
        reasoning_output: optional(&v[completion]["reasoning_tokens"])?,
    };
    let total = u.total()?;
    if optional(&v["total_tokens"])?.is_some_and(|n| n != total) {
        return Err(Error::Protocol);
    }
    Ok(Some(u))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn missing_details_are_unknown_and_invalid_counters_fail() -> Result<()> {
        assert_eq!(parse(&Value::Null, false)?, None);
        let u=parse(&json!({"input_tokens":10,"output_tokens":3,"input_tokens_details":{"cached_tokens":5}}),false)?.unwrap();
        assert_eq!(
            (u.total()?, u.cached_input, u.reasoning_output),
            (13, Some(5), None)
        );
        for bad in [
            json!({"input_tokens":1,"output_tokens":4,"total_tokens":9}),
            json!({"input_tokens":1,"output_tokens":4,"output_tokens_details":{"reasoning_tokens":5}}),
            json!({"input_tokens":1,"output_tokens":4,"input_tokens_details":{"cached_tokens":2}}),
            json!({"input_tokens":u64::MAX,"output_tokens":1}),
            json!({"input_tokens":-1,"output_tokens":1}),
        ] {
            assert_eq!(parse(&bad, false), Err(Error::Protocol));
        }
        Ok(())
    }
}

//! Model-specific options for the runtime's constrained text/function contract.
use serde_json::{Value, json};
use toma_core::{Error, Result};

#[derive(Default)]
pub(crate) struct Options {
    fields: serde_json::Map<String, Value>,
}

impl Options {
    pub fn add(&mut self, key: &str, value: Value, responses: bool) -> Result<()> {
        let valid = match key {
            "temperature" => value.as_f64().is_some_and(|x| (0.0..=2.0).contains(&x)),
            "top_p" => value.as_f64().is_some_and(|x| (0.0..=1.0).contains(&x)),
            "prompt_cache_retention" => matches!(value.as_str(), Some("in_memory" | "24h")),
            "prompt_cache_key" | "safety_identifier" | "service_tier" => {
                value.as_str().is_some_and(|s| !s.trim().is_empty())
            }
            "metadata" => value.as_object().is_some_and(|o| {
                o.len() <= 16
                    && o.iter()
                        .all(|(k, v)| k.len() <= 64 && v.as_str().is_some_and(|s| s.len() <= 512))
            }),
            "reasoning" | "text" | "prompt_cache_options" if responses => value.is_object(),
            "reasoning_effort" | "verbosity" if !responses => value.is_string(),
            "response_format" if !responses => value.is_object(),
            "frequency_penalty" | "presence_penalty" if !responses => {
                value.as_f64().is_some_and(|x| (-2.0..=2.0).contains(&x))
            }
            "stop" if !responses => value.is_string() || value.is_array(),
            _ => false,
        };
        if !valid {
            return Err(Error::Config("invalid or reserved model option".into()));
        }
        self.fields.insert(key.to_owned(), value);
        Ok(())
    }
    pub fn apply(&self, body: &mut Value) {
        for (key, v) in &self.fields {
            body[key] = v.clone();
        }
    }
}

pub(crate) fn schema(name: &str, schema: Value) -> Result<Value> {
    if !super::function_name(name) || schema["type"] != "object" {
        return Err(Error::InvalidInput);
    }
    Ok(json!({"name":name,"schema":schema,"strict":true}))
}

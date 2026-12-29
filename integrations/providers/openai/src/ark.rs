//! Explicit dialect differences for Volcengine Ark. No routing by hostname.
use crate::{Continuation, OpenAi, Responses};
use serde_json::{Value, json};
use toma_core::{Error, Result};

pub const BEIJING: &str = "https://ark.cn-beijing.volces.com/api/v3";

/// Provider-side thinking and caching depend on the selected endpoint and model revision.
#[derive(Default, Clone, Copy)]
pub struct Ark {
    thinking: Option<bool>,
    cache: bool,
}

impl Ark {
    pub fn thinking(mut self, enabled: bool) -> Self {
        self.thinking = Some(enabled);
        self
    }
    /// Explicit cache writes may incur storage charges. Requires PreviousResponse.
    pub fn explicit_cache(mut self) -> Self {
        self.cache = true;
        self
    }

    pub(super) fn cached(&self) -> bool {
        self.cache
    }

    fn tune(&self, body: &mut Value) -> Result<()> {
        if !body["prompt_cache_options"].is_null()
            || !body["prompt_cache_retention"].is_null()
            || !body["reasoning"]["context"].is_null()
        {
            return Err(Error::UnsupportedModel);
        }
        if let Some(enabled) = self.thinking {
            let effort = body["reasoning"]["effort"]
                .as_str()
                .or_else(|| body["reasoning_effort"].as_str());
            if effort.is_some_and(|v| matches!(v, "none" | "minimal") == enabled) {
                return Err(Error::Config("conflicting thinking and effort".into()));
            }
            body["thinking"] = json!({"type":if enabled{"enabled"}else{"disabled"}});
        }
        Ok(())
    }
    pub(super) fn chat(&self, body: &mut Value) -> Result<()> {
        if self.cache {
            return Err(Error::UnsupportedModel);
        }
        self.tune(body)?;
        body.as_object_mut().ok_or(Error::Protocol)?.remove("store");
        if let Some(msg) = body["messages"].as_array_mut().and_then(|m| m.first_mut())
            && msg["role"] == "developer"
        {
            msg["role"] = "system".into();
        }
        Ok(())
    }
    pub(super) fn responses(&self, body: &mut Value, mode: Continuation) -> Result<()> {
        self.tune(body)?;
        // Do not assume support for OpenAI-only control fields. Local checks
        // still enforce the configured batch and tool policy on every reply.
        let map = body.as_object_mut().ok_or(Error::Protocol)?;
        map.remove("include");
        map.remove("parallel_tool_calls");
        if let Some(tools) = map.get_mut("tools").and_then(Value::as_array_mut) {
            for tool in tools {
                if tool["strict"] == true {
                    return Err(Error::UnsupportedModel);
                }
                tool.as_object_mut()
                    .ok_or(Error::Protocol)?
                    .remove("strict");
            }
        }
        if self.cache {
            if mode != Continuation::PreviousResponse {
                return Err(Error::Config(
                    "Ark cache requires stored continuation".into(),
                ));
            }
            // Ark forbids top-level instructions with caching. Seed the system
            // message once; the cursor binds subsequent requests to these instructions.
            if let Some(instructions) = map.remove("instructions")
                && !map.contains_key("previous_response_id")
            {
                map.get_mut("input")
                    .and_then(Value::as_array_mut)
                    .ok_or(Error::Protocol)?
                    .insert(0, json!({"role":"system","content":instructions}));
            }
            map.insert("caching".into(), json!({"type":"enabled"}));
        }
        Ok(())
    }
}

impl OpenAi {
    /// Opt in to Ark Chat formatting. The host still chooses the URL and key.
    pub fn ark(mut self, options: Ark) -> Self {
        self.ark = Some(options);
        self
    }
}
impl Responses {
    /// Opt in to Ark Responses formatting, independently of the endpoint.
    pub fn ark(mut self, options: Ark) -> Self {
        self.transport = self.transport.ark(options);
        self.reset_binding();
        self
    }
}

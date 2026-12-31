//! Content logging is isolated from the metadata path. Construct a sanitized
//! copy before calling the logger. Do not serialize transport state or media.
use super::*;
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;
use toma_model::{LogText, ModelRequest};

const TARGET: &str = "toma::payload";
const LIMIT: usize = 32 * 1024;
const OMIT: &str = "[omitted]";
const MASK: &str = "*";

// Match an entire header or quoted field before replacing known literals.
// This also covers snippets such as shell arguments and pasted configuration.
static HEADERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(\b(?:proxy-authorization|authorization|set-cookie|cookie|x-api-key)\s*:\s*)[^\r\n]*",
    )
    .unwrap()
});
static FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
        ((?:[\w.-]*(?:api[-_\x20]?key|access[-_\x20]?key(?:[-_\x20]?id)?|
            (?:private|signing|encryption|sign|client)[-_\x20]?key|secret(?:[-_\x20]?key)?|password|passwd|passphrase|
            pwd|token|auth|authorization|credentials?|signature|cookie)|
            \b(?:key|ak|sk)|密钥|秘钥|密码|令牌)["']?\s*(?:[:=：]|(?:是|\bis\b)\s*[:=：]?)\s*)
        (?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|[^\s,;}\]]+)
    "#,
    )
    .unwrap()
});
static OPTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
        (--(?:api[-_]?key|password|token|secret|access[-_]?token)\s+)
        (?:"[^"]*"|'[^']*'|\S+)
    "#,
    )
    .unwrap()
});
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
        \b(?:bearer|basic)\s+[^\s"',;]+|
        (?-u:\b)(?:sk-|gh[pousr]_|github_pat_|xox[baprs]-|AKIA|AIza)[a-z0-9._+/=-]{4,}|
        eyJ[a-z0-9_-]+\.[a-z0-9_-]+\.[a-z0-9_-]+|
        [a-z][a-z0-9+.-]*://[^\s"'<>]*[?@][^\s"'<>]*
    "#,
    )
    .unwrap()
});

fn secret(key: &str) -> bool {
    let key = key
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase();
    matches!(
        key.as_str(),
        "key" | "ak" | "sk" | "auth" | "bearer" | "pwd"
    ) || [
        "apikey",
        "token",
        "accesskey",
        "secret",
        "privatekey",
        "signingkey",
        "signkey",
        "clientkey",
        "encryptionkey",
        "password",
        "passwd",
        "passphrase",
        "authorization",
        "credential",
        "signature",
        "cookie",
        "密钥",
        "秘钥",
        "密码",
        "令牌",
    ]
    .iter()
    .any(|s| key.contains(s))
}

impl Runtime {
    /// Also mask an application-specific opaque credential wherever it occurs.
    pub fn redact_log_secret(mut self, value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if value.is_empty() {
            return Err(Error::Config("empty log secret".into()));
        }
        self.log_secrets.push(value);
        self.log_secrets.sort_by_key(|v| std::cmp::Reverse(v.len()));
        Ok(self)
    }
}

pub(super) struct Payload<'a>(pub &'a Runtime);

struct CopyBudget(usize);
impl CopyBudget {
    fn spend(&mut self, n: usize) -> bool {
        self.0 = self.0.saturating_sub(n);
        self.0 != 0
    }
}

impl Payload<'_> {
    // Only registered names after visibility checks. Never format a path,
    // caller identity, model-supplied call ID or a free-form label here.
    pub(super) fn label(&self, name: &str) -> String {
        if name.is_empty()
            || name.len() > 96
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        {
            return OMIT.into();
        }
        self.plain(name)
    }

    fn plain(&self, s: &str) -> String {
        if s.contains("-----BEGIN ") || s.trim_start().starts_with("data:") {
            return MASK.into();
        }
        let headers = HEADERS.replace_all(s, "${1}*");
        let tokens = TOKEN.replace_all(&headers, MASK);
        let options = OPTION.replace_all(&tokens, "${1}*");
        let fields = FIELD.replace_all(&options, "${1}*");
        // A session may contain text from a previous provider.
        let providers = self.0.models.values().map(|model| model.provider.as_ref());
        LogText::redacted(providers, &fields, &self.0.log_secrets).into_owned()
    }
    fn text(&self, s: &str, budget: &mut CopyBudget, depth: usize) -> Value {
        if depth > 16 || s.len() > budget.0 {
            budget.0 = 0;
            return OMIT.into();
        }
        if s.trim_start().starts_with(['{', '['])
            && let Ok(inner) = serde_json::from_str::<Value>(s)
        {
            return Value::String(self.value(&inner, budget, depth + 1).to_string());
        }
        budget.spend(s.len() + 2);
        self.plain(s).into()
    }
    fn value(&self, v: &Value, budget: &mut CopyBudget, depth: usize) -> Value {
        if depth > 16 || !budget.spend(2) {
            return OMIT.into();
        }
        match v {
            Value::Object(map) => {
                // Header lists are often represented as {"name": ..., "value": ...}.
                if map.len() > budget.0 / 4 {
                    return OMIT.into();
                }
                let private = map.iter().any(|(k, v)| {
                    matches!(k.to_ascii_lowercase().as_str(), "name" | "key" | "header")
                        && v.as_str().is_some_and(|s| s.len() > LIMIT || secret(s))
                });
                let mut result = serde_json::Map::new();
                for (key, val) in map {
                    if !budget.spend(key.len() + 4) {
                        return OMIT.into();
                    }
                    let data = if secret(key)
                        || private && !matches!(key.as_str(), "name" | "key" | "header")
                    {
                        MASK.into()
                    } else {
                        self.value(val, budget, depth + 1)
                    };
                    result.insert(self.plain(key), data);
                }
                result.into()
            }
            Value::Array(items) => {
                if items.len() == 2
                    && items[0]
                        .as_str()
                        .is_some_and(|s| s.len() > LIMIT || secret(s))
                {
                    return json!([MASK, MASK]);
                }
                let mut result = vec![];
                for item in items {
                    if budget.0 == 0 {
                        return OMIT.into();
                    }
                    result.push(self.value(item, budget, depth + 1));
                }
                result.into()
            }
            Value::String(s) => self.text(s, budget, depth),
            _ => v.clone(),
        }
    }

    pub(super) fn preview(&self, value: &Value) -> String {
        let mut text = Self::line(self.value(value, &mut CopyBudget(LIMIT), 0));
        // Work on the masked copy, never the source or a prefix of an unmasked secret.
        if toma_context::bound_text(&mut text, 512).is_err() {
            return OMIT.into();
        }
        text
    }

    fn line(content: Value) -> String {
        let line = content.to_string();
        if line.len() > LIMIT {
            r#""[omitted]""#.into()
        } else {
            line
        }
    }

    fn emit(&self, j: &Journal<'_>, step: u32, event: &'static str, content: Value) {
        log::trace!(
            target: TARGET,
            "run={} step={} event={} data={}",
            j.id, step, event, Self::line(content),
        );
    }

    pub fn prompt(&self, j: &Journal<'_>, req: &ModelRequest<'_>) {
        if !log::log_enabled!(target: TARGET, log::Level::Trace) {
            return;
        }
        let mut budget = CopyBudget(LIMIT);
        let instructions = self.text(req.instructions, &mut budget, 0);
        let mut history = vec![];
        for turn in req.history {
            if !budget.spend(32) {
                history.push(json!(OMIT));
                break;
            }
            let item = match turn {
                Turn::User(text) => json!({"user":self.text(text,&mut budget,0)}),
                Turn::UserParts(parts) => {
                    let mut data = vec![];
                    for part in parts {
                        if !budget.spend(12) {
                            data.push(json!(OMIT));
                            break;
                        }
                        data.push(match part {
                            ContentPart::Text(text) => self.text(text, &mut budget, 0),
                            _ => json!("[media]"),
                        })
                    }
                    json!({"user":data})
                }
                Turn::Assistant(Reply::Final(v)) => {
                    json!({"assistant":self.value(v,&mut budget,0)})
                }
                // Tool data is emitted once at dispatch and completion, not duplicated here.
                Turn::Assistant(Reply::Call(_)) => json!("[tool_call]"),
                Turn::ToolResult { .. } => json!("[tool_result]"),
            };
            history.push(item);
        }
        self.emit(
            j,
            j.step,
            "prompt",
            json!({"instructions":instructions,"history":history}),
        );
    }
    fn arguments(&self, call: &ToolCall) -> Value {
        let mut budget = CopyBudget(LIMIT);
        let name = self.text(&call.name, &mut budget, 0);
        let args = self.value(&call.arguments, &mut budget, 0);
        json!({"tool":name,"arguments":args})
    }

    pub fn call(&self, j: &Journal<'_>, step: u32, call: &ToolCall) {
        if log::log_enabled!(target: TARGET, log::Level::Trace) {
            self.emit(j, step, "tool_call", self.arguments(call));
        }
    }

    pub fn write(&self, revision: u64, call: &ToolCall) {
        if log::log_enabled!(target: TARGET, log::Level::Trace) {
            log::trace!(
                target: TARGET,
                "revision={revision} event=write_arguments data={}",
                Self::line(self.arguments(call)),
            );
        }
    }

    pub fn result(&self, j: &Journal<'_>, step: u32, tool: Option<&str>, value: &Value) {
        if !log::log_enabled!(target: TARGET, log::Level::Trace) {
            return;
        }
        let mut budget = CopyBudget(LIMIT);
        let data = self.value(value, &mut budget, 0);
        if let Some(tool) = tool {
            self.emit(
                j,
                step,
                "tool_result",
                json!({"tool":self.text(tool,&mut budget,0),"result":data}),
            );
        } else {
            self.emit(j, step, "answer", data);
        }
    }
}

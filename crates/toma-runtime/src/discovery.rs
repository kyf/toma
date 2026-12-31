//! Search only the live, scoped declarations on this agent, never a global index.
use super::*;
use serde_json::{Value, json};
impl Runtime {
    /// Add the registered name to the agent to defer schemas until its first search.
    pub fn tool_search(self, name: &str, limit: usize) -> Result<Self> {
        if !(1..=32).contains(&limit) {
            return Err(Error::Config("invalid tool search limit".into()));
        }
        let description = "Find tools by name or keywords. Search alone. Matching definitions replace the current selection on the next turn.";
        let input_schema = json!({
            "type":"object",
            "properties":{"query":{"type":"string","minLength":1,"maxLength":256}},
            "required":["query"],
            "additionalProperties":false
        });
        let spec = ToolSpec {
            name: name.into(),
            description: description.into(),
            input_schema,
        };
        self.register(spec, Binding::Search(limit))
    }
    pub(super) fn menu(&self, mut specs: Vec<ToolSpec>, interactive: bool) -> Result<Menu> {
        let mut index = None;
        for (i, spec) in specs.iter().enumerate() {
            match self.tools.get(&spec.name).map(|e| &e.binding) {
                Some(Binding::Search(_) | Binding::Plan(_)) if !interactive => {
                    return Err(Error::UnsupportedModel);
                }
                Some(Binding::Search(_)) if index.is_some() => {
                    return Err(Error::Config("multiple search tools".into()));
                }
                Some(Binding::Search(_)) => index = Some(i),
                _ => {}
            }
        }
        Ok(if let Some(i) = index {
            let search = specs.remove(i);
            Menu {
                catalog: specs,
                visible: vec![search],
            }
        } else {
            Menu {
                catalog: vec![],
                visible: specs,
            }
        })
    }
}
pub(super) struct Menu {
    catalog: Vec<ToolSpec>,
    pub visible: Vec<ToolSpec>,
}
impl Menu {
    /// Search can hide a prior declaration. Its results still require a live binding.
    pub fn check_history(
        &self,
        runtime: &Runtime,
        scope: &Scope,
        history: &[Turn],
        skills: &skills::Activation<'_>,
    ) -> Result<()> {
        skills.check()?;
        if !self.catalog.is_empty() {
            for turn in history {
                if let Turn::Assistant(Reply::Call(call)) = turn
                    && !skills.internal(&call.name)
                {
                    runtime.check_tool_binding(scope, &call.name)?;
                }
            }
        }
        Ok(())
    }
    pub fn search(
        &mut self,
        runtime: &Runtime,
        scope: &Scope,
        args: Value,
        limit: usize,
        journal: &Journal<'_>,
    ) -> Result<Value> {
        let query = args["query"]
            .as_str()
            .filter(|q| !q.trim().is_empty() && q.len() <= 256)
            .ok_or(Error::InvalidInput)?;
        if !args.as_object().is_some_and(|v| v.len() == 1) {
            return Err(Error::InvalidInput);
        }
        let query = query.trim().to_lowercase();

        let mut hits = Vec::new();
        for spec in &self.catalog {
            match runtime.check_tool_binding(scope, &spec.name) {
                Err(Error::Denied) => continue,
                Err(e) => return Err(e),
                Ok(()) => {}
            }
            let score = score(&spec.name, &spec.description, &query);
            if score > 0 {
                hits.push((std::cmp::Reverse(score), spec));
            }
        }
        hits.sort_unstable_by(|(a, x), (b, y)| a.cmp(b).then(x.name.cmp(&y.name)));
        let total = hits.len();
        self.visible.truncate(1);
        self.visible
            .extend(hits.iter().take(limit).map(|(_, spec)| (*spec).clone()));
        runtime.check_offers(scope, &self.visible)?;
        log::debug!(target: "toma::tool",
            "run={} step={} event=tool_matches matched={total} selected={} limit={limit}",
            journal.id, journal.step, self.visible.len()-1);
        if log::log_enabled!(target: "toma::tool", log::Level::Trace) {
            for (index, (std::cmp::Reverse(score), spec)) in hits.iter().take(limit).enumerate() {
                log::trace!(target: "toma::tool",
                    "run={} step={} event=tool_rank rank={} score={score} tool={}",
                    journal.id, journal.step, index+1, payload::Payload(runtime).label(&spec.name));
            }
        }
        let names: Vec<_> = self.visible.iter().skip(1).map(|t| &t.name).collect();
        Ok(json!({"available":names}))
    }
}

pub(super) fn score(name: &str, description: &str, query: &str) -> usize {
    let name = name.to_lowercase();
    let desc = description.to_lowercase();
    if name == query {
        1000
    } else {
        query
            .split_whitespace()
            .take(16)
            .map(|t| {
                if name.contains(t) {
                    4
                } else if desc.contains(t) {
                    1
                } else {
                    0
                }
            })
            .sum::<usize>()
    }
}

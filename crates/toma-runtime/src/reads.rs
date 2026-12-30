//! Run an approved group of independent reads in the request future.
//! No spawned work can outlive cancellation.
use super::*;
use futures_util::future::try_join_all;
use serde_json::Value;
#[derive(Default)]
pub(super) struct ReadConfig {
    names: HashSet<String>,
    width: usize,
}

impl Entry {
    pub(super) fn bound(&self, mut output: Value) -> Result<Value> {
        if let (Some(limit), Value::String(text)) = (self.text_limit, &mut output) {
            toma_context::bound_text(text, limit)?;
        }
        Ok(output)
    }
}
impl Runtime {
    /// Bound native text outputs only. Structured values are preserved.
    pub fn tool_text_limit(mut self, name: &str, limit: usize) -> Result<Self> {
        let entry = self
            .tools
            .get_mut(name)
            .ok_or_else(|| Error::Unknown(name.into()))?;
        if limit < 64 || entry.text_limit.is_some() || !matches!(entry.binding, Binding::Native(_))
        {
            return Err(Error::Config("invalid tool text limit".into()));
        }
        entry.text_limit = Some(limit);
        Ok(self)
    }
    /// The trusted host attests these handlers are independent, read-only and safe
    /// to drop. Width applies to each run, not to the entire process.
    pub fn parallel_reads<'a>(
        mut self,
        width: usize,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self> {
        if self.reads.width != 0 || !(2..=32).contains(&width) {
            return Err(Error::Config("invalid read concurrency".into()));
        }
        for name in names {
            if !matches!(
                self.tools.get(name).map(|e| &e.binding),
                Some(Binding::Native(_))
            ) || !self.reads.names.insert(name.into())
            {
                return Err(Error::Config("invalid read binding".into()));
            }
        }
        if self.reads.names.is_empty() {
            return Err(Error::Config("empty read list".into()));
        }
        self.reads.width = width;
        Ok(self)
    }
    pub(super) fn read_width(
        &self,
        calls: &[ToolCall],
        journal: &Journal<'_>,
    ) -> (usize, &'static str) {
        if journal.control.is_some() {
            (0, "instance_control")
        } else if self.reads.width == 0 {
            (0, "parallel_disabled")
        } else if !calls.iter().all(|c| self.reads.names.contains(&c.name)) {
            (0, "not_all_parallel_reads")
        } else {
            (self.reads.width, "independent_reads")
        }
    }

    pub(super) async fn read_group(
        &self,
        scope: &Scope,
        journal: &mut Journal<'_>,
        cancel: &Cancellation,
        deadline: tokio::time::Instant,
        calls: &[ToolCall],
        skills: &skills::Activation<'_>,
    ) -> Result<Vec<Value>> {
        // The outer loop already charged the first call. Admit the whole group
        // before polling any handler, with one charged step per action.
        let first = journal.step;
        for call in calls.iter().skip(1) {
            journal.step += 1;
            journal.record(EventKind::Proposed(ActionKind::Tool));
            self.before_dispatch(scope, journal, cancel, deadline, || {
                Action::CallTool(call.clone())
            })?;
        }
        for call in calls {
            journal.record(EventKind::ToolStarted {
                name: call.name.clone(),
            });
            self.check_tool_binding(scope, &call.name)?;
            journal.check_wait(cancel, deadline)?;
        }
        let view = &*journal;
        let results = try_join_all(calls.iter().enumerate().map(|(index, call)| async move {
            let step = first + index as u32;
            let trace =
                diagnostics::ToolTrace::start(self, view.id, step, &call.name, "parallel_read");
            let result = async {
                let entry = self.tools.get(&call.name).ok_or(Error::Denied)?;
                let Binding::Native(tool) = &entry.binding else {
                    return Err(Error::Denied);
                };
                payload::Payload(self).call(view, step, call);
                self.before_dispatch(scope, view, cancel, deadline, || {
                    Action::CallTool(call.clone())
                })?;
                tool.check_binding(scope)?;
                skills.check()?;
                view.check_wait(cancel, deadline)?;
                entry.bound(tool.call(scope, call.arguments.clone()).await?)
            }
            .await;
            trace.finish(result)
        }))
        .await?;
        // Commit in proposal order only after every member succeeded.
        for call in calls {
            self.check_tool_binding(scope, &call.name)?;
            journal.record(EventKind::ToolFinished {
                name: call.name.clone(),
            });
            journal.check_wait(cancel, deadline)?;
        }
        Ok(results)
    }
}

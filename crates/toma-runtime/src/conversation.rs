//! Editing a visible transcript invalidates any opaque provider lineage.
use super::*;
pub use toma_context::ContextStats;
type Summarizer = dyn Fn(&[Turn]) -> Result<String> + Send + Sync;
#[derive(Clone)]
pub(super) struct AutoCompact {
    threshold: usize,
    keep: usize,
    max_bytes: usize,
    summarize: Arc<Summarizer>,
}
impl Session<'_> {
    pub fn context_stats(&self) -> Result<ContextStats> {
        toma_context::stats(&self.history.turns)
    }
    /// A fork inherits the authenticated scope and visible history. It always
    /// starts a fresh provider chain.
    pub fn fork(&self) -> Self {
        Self {
            runtime: self.runtime,
            agent: self.agent,
            scope: self.scope.clone(),
            history: self.history.fork(),
            state: ModelState::default(),
            max_pairs: self.max_pairs,
            auto_compact: self.auto_compact.clone(),
        }
    }
    /// Remove whole pairs. Does not reverse an operation or delete remote data.
    pub fn rewind(&mut self, pairs: usize) -> Result<()> {
        self.history.rewind(pairs)?;
        if pairs > 0 {
            self.state.clear();
        }
        Ok(())
    }
    pub fn compact(
        &mut self,
        keep_recent: usize,
        max_bytes: usize,
        summarize: impl FnOnce(&[Turn]) -> Result<String>,
    ) -> Result<ContextStats> {
        if self.history.restrict(self.runtime, &self.scope) {
            self.state.clear();
        }
        let stats =
            toma_context::compact(&mut self.history.turns, keep_recent, max_bytes, summarize)?;
        self.state.clear();
        self.history.compacted(keep_recent);
        Ok(stats)
    }
    /// Try a bounded local summary after successful delivery and before eviction.
    /// The callback must be synchronous, non-blocking and side-effect free.
    pub fn with_auto_compaction(
        mut self,
        threshold_bytes: usize,
        keep_recent: usize,
        max_summary_bytes: usize,
        summarize: impl Fn(&[Turn]) -> Result<String> + Send + Sync + 'static,
    ) -> Result<Self> {
        if threshold_bytes == 0
            || keep_recent == 0
            || keep_recent >= self.max_pairs
            || max_summary_bytes == 0
        {
            return Err(Error::Config("invalid automatic compaction limits".into()));
        }
        self.auto_compact = Some(AutoCompact {
            threshold: threshold_bytes,
            keep: keep_recent,
            max_bytes: max_summary_bytes,
            summarize: Arc::new(summarize),
        });
        Ok(self)
    }
    pub(super) fn maintain_window(&mut self) {
        if let Some(options) = self.auto_compact.clone()
            && self.history.len() >= options.keep + 2
            && (self.history.len() > self.max_pairs
                || self
                    .context_stats()
                    .is_ok_and(|s| s.bytes >= options.threshold))
        {
            // Failed summaries leave the prefix intact and follow the normal FIFO policy.
            let _ = self.compact(options.keep, options.max_bytes, |turns| {
                (options.summarize)(turns)
            });
        }
        if self.history.len() > self.max_pairs {
            self.history.evict();
            self.state.clear();
        }
    }
}

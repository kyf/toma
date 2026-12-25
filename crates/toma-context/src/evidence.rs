//! Explicit per-request knowledge and memory input. This is data in the user
//! turn, never a replacement for system instructions or a grant to call tools.
use crate::window::size;
use serde::Serialize;
use std::collections::HashSet;
use toma_core::{Error, Result, Scope};
use toma_knowledge::{Citation, Passage, Retrieval};
use toma_memory::{FactStore, MemoryBank, MemoryFact, MemoryKey};

const MAX_INPUT: usize = 64 * 1024;
const MAX_FACTS: usize = 16;

#[derive(Serialize)]
struct Input<'a> {
    question: &'a str,
    knowledge: Vec<&'a Passage>,
    memory: Vec<Fact>,
}

// Explicit wire projection. Keys, deadlines and authentication stay local.
#[derive(Serialize)]
struct Fact {
    revision: u64,
    source: String,
    version: String,
    text: String,
}

struct Memories<'a> {
    bank: &'a MemoryBank,
    store: &'a dyn FactStore,
    keys: &'a [MemoryKey],
}

struct Selected {
    index: usize,
    revision: u64,
    fact: MemoryFact,
}

/// Each request is bound to an existing retrieval, optionally supplemented by
/// explicit host-selected memory keys. No implicit store or catalog scans.
pub struct EvidenceRequest<'a> {
    retrieval: &'a Retrieval,
    memories: Option<Memories<'a>>,
}

impl<'a> EvidenceRequest<'a> {
    pub fn new(retrieval: &'a Retrieval) -> Self {
        Self {
            retrieval,
            memories: None,
        }
    }

    pub fn with_memory(
        mut self,
        bank: &'a MemoryBank,
        store: &'a dyn FactStore,
        keys: &'a [MemoryKey],
    ) -> Result<Self> {
        if self.memories.is_some()
            || keys.is_empty()
            || keys.len() > MAX_FACTS
            || keys.iter().collect::<HashSet<_>>().len() != keys.len()
        {
            return Err(Error::InvalidInput);
        }
        self.memories = Some(Memories { bank, store, keys });
        Ok(self)
    }

    /// Reserve the complete question and envelope first, followed by ranked
    /// knowledge and finally by facts in host order. Never split a fragment.
    pub async fn prepare(
        self,
        scope: &Scope,
        purpose: &str,
        question: &str,
        max_bytes: usize,
    ) -> Result<PreparedEvidence<'a>> {
        if !(1..=MAX_INPUT).contains(&max_bytes) || question.trim().is_empty() {
            return Err(Error::InvalidInput);
        }
        if question.len() > max_bytes {
            return Err(Error::ContextLimit);
        }
        let mut input = Input {
            question,
            knowledge: vec![],
            memory: vec![],
        };
        let mut left = max_bytes
            .checked_sub(size(&input)?)
            .ok_or(Error::ContextLimit)?;
        let mut citations = Vec::new();
        for passage in self.retrieval.read(scope, purpose)? {
            let bytes = size(passage)? + usize::from(!input.knowledge.is_empty());
            if bytes <= left {
                left -= bytes;
                input.knowledge.push(passage);
                citations.push(passage.citation.clone());
            }
        }
        let mut selected = Vec::new();
        if let Some(source) = &self.memories {
            if source
                .keys
                .iter()
                .any(|k| k.scope() != scope || k.purpose() != purpose)
            {
                return Err(Error::Denied);
            }
            for (index, key) in source.keys.iter().enumerate() {
                let snapshot = source.bank.recall(source.store, key).await?;
                let Some(fact) = snapshot.fact else { continue };
                let row = Fact {
                    revision: snapshot.revision,
                    source: fact.source.clone(),
                    version: fact.version.clone(),
                    text: fact.text.clone(),
                };
                let bytes = size(&row)? + usize::from(!input.memory.is_empty());
                if bytes <= left {
                    left -= bytes;
                    input.memory.push(row);
                    selected.push(Selected {
                        index,
                        revision: snapshot.revision,
                        fact,
                    });
                }
            }
        }
        let json = serde_json::to_string(&input).map_err(|_| Error::Protocol)?;
        if json.len() != max_bytes - left {
            return Err(Error::Protocol);
        }
        Ok(PreparedEvidence {
            request: self,
            scope: scope.clone(),
            purpose: purpose.into(),
            json,
            citations,
            selected,
        })
    }
}

/// Retain privately until delivery. Never serialize the guard itself or
/// silently refresh stale data under an already generated answer.
pub struct PreparedEvidence<'a> {
    request: EvidenceRequest<'a>,
    scope: Scope,
    purpose: String,
    json: String,
    citations: Vec<Citation>,
    selected: Vec<Selected>,
}

impl PreparedEvidence<'_> {
    async fn check_memory(&self, scope: &Scope, purpose: &str) -> Result<()> {
        if &self.scope != scope || self.purpose != purpose {
            return Err(Error::Denied);
        }
        if let Some(source) = &self.request.memories {
            for cached in &self.selected {
                let current = source
                    .bank
                    .recall(source.store, &source.keys[cached.index])
                    .await?;
                if current.revision != cached.revision
                    || current.fact.as_ref() != Some(&cached.fact)
                {
                    return Err(Error::Conflict);
                }
            }
        }
        Ok(())
    }

    // Permissions and deadlines on earlier items can change while awaiting
    // later reads. Check again with no further await before releasing data.
    fn recheck(&self) -> Result<()> {
        if let Some(source) = &self.request.memories {
            for cached in &self.selected {
                source
                    .bank
                    .recheck_disclosure(&source.keys[cached.index], &cached.fact)?;
            }
        }
        Ok(())
    }

    /// Recheck current access and every included fact just before submission.
    /// The runtime must still enforce its own complete request budget.
    pub async fn input(&self, scope: &Scope, purpose: &str) -> Result<&str> {
        self.check_memory(scope, purpose).await?;
        self.request.retrieval.read(scope, purpose)?;
        self.recheck()?;
        Ok(&self.json)
    }

    /// Only citations actually present in the submitted input are eligible.
    /// Revalidate all selected facts, including those not mentioned in the answer.
    pub async fn verify(
        &self,
        scope: &Scope,
        purpose: &str,
        proposed: &[Citation],
    ) -> Result<Vec<&Passage>> {
        self.check_memory(scope, purpose).await?;
        let passages = self.request.retrieval.verify(scope, purpose, proposed)?;
        if proposed.iter().any(|c| !self.citations.contains(c)) {
            return Err(Error::InvalidOutput);
        }
        self.recheck()?;
        Ok(passages)
    }
}

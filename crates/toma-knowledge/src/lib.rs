//! Bounded, in-memory evidence retrieval. A versioned reference is useful only
//! within its authenticated scope, purpose and the original retrieval.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, sync::Arc};
use toma_core::{Error, Result, Scope};

const MAX_PASSAGES: usize = 4096;
pub const MAX_PASSAGE_BYTES: usize = 8192;
const MAX_RESULTS: usize = 32;
const MAX_TEXT_BYTES: usize = 64 * 1024;

fn valid(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

fn binding(scope: &Scope, purpose: &str) -> Result<()> {
    if ![&scope.tenant, &scope.subject, &scope.session]
        .iter()
        .all(|id| valid(id))
        || !valid(purpose)
    {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

/// Host-assigned public source aliases, never paths or credentials. A model
/// may suggest references, but only Retrieval::verify can resolve them.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Citation {
    pub source: String,
    pub version: String,
    pub fragment: String,
}

/// Only these fields may enter the tool result. The authorization binding
/// and ranking internals never get serialized with the text.
#[derive(Clone, Serialize)]
pub struct Passage {
    pub citation: Citation,
    pub text: String,
}

struct Entry {
    scope: Scope,
    purpose: String,
    passage: Arc<Passage>,
}

type Authorize = dyn Fn(&Scope, &str, &Citation) -> bool + Send + Sync;

/// A small host-managed catalog. No file access, implicit sharing or embeddings.
pub struct KnowledgeBase {
    authorize: Arc<Authorize>,
    entries: Vec<Entry>,
}

impl KnowledgeBase {
    /// The callback must be fast and check current access to this exact version.
    pub fn new(
        authorize: impl Fn(&Scope, &str, &Citation) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            authorize: Arc::new(authorize),
            entries: vec![],
        }
    }

    /// Register a complete, immutable fragment. A text change requires a new
    /// reference. The host must authorize ingestion separately from reading.
    pub fn insert(
        &mut self,
        scope: &Scope,
        purpose: &str,
        citation: Citation,
        text: &str,
    ) -> Result<()> {
        binding(scope, purpose)?;
        if !valid(&citation.source)
            || !valid(&citation.version)
            || !valid(&citation.fragment)
            || text.trim().is_empty()
            || text.len() > MAX_PASSAGE_BYTES
        {
            return Err(Error::InvalidInput);
        }
        if let Some(old) = self
            .entries
            .iter()
            .find(|e| e.scope == *scope && e.purpose == purpose && e.passage.citation == citation)
        {
            return if old.passage.text == text {
                Ok(())
            } else {
                Err(Error::Conflict)
            };
        }
        if self.entries.len() >= MAX_PASSAGES {
            return Err(Error::Full);
        }
        self.entries.push(Entry {
            scope: scope.clone(),
            purpose: purpose.into(),
            passage: Arc::new(Passage {
                citation,
                text: text.into(),
            }),
        });
        Ok(())
    }

    /// Match distinct whitespace-separated terms as ASCII-case-insensitive
    /// substrings. Only authorized rows participate in ranking and budgets.
    /// The byte bound covers complete UTF-8 text, not wire encoding or IDs.
    pub fn search(
        &self,
        scope: &Scope,
        purpose: &str,
        query: &str,
        limit: usize,
        max_text_bytes: usize,
    ) -> Result<Retrieval> {
        binding(scope, purpose)?;
        if !(1..=MAX_RESULTS).contains(&limit)
            || !(1..=MAX_TEXT_BYTES).contains(&max_text_bytes)
            || query.len() > 512
        {
            return Err(Error::InvalidInput);
        }
        let query = query.to_ascii_lowercase();
        let terms: BTreeSet<_> = query.split_whitespace().collect();
        if !(1..=16).contains(&terms.len()) {
            return Err(Error::InvalidInput);
        }
        let mut ranked = Vec::new();
        for entry in &self.entries {
            let passage = &entry.passage;
            if entry.scope != *scope
                || entry.purpose != purpose
                || !(self.authorize)(scope, purpose, &passage.citation)
            {
                continue;
            }
            let text = passage.text.to_ascii_lowercase();
            let score = terms.iter().filter(|term| text.contains(**term)).count();
            if score > 0 {
                ranked.push((score, passage));
            }
        }
        ranked
            .sort_unstable_by(|(a, x), (b, y)| b.cmp(a).then_with(|| x.citation.cmp(&y.citation)));
        let mut remaining = max_text_bytes;
        let mut hits = Vec::with_capacity(limit);
        for (_, passage) in ranked {
            if passage.text.len() <= remaining {
                remaining -= passage.text.len();
                hits.push(Arc::clone(passage));
                if hits.len() == limit {
                    break;
                }
            }
        }
        Ok(Retrieval {
            scope: scope.clone(),
            purpose: purpose.into(),
            authorize: Arc::clone(&self.authorize),
            hits,
        })
    }
}

/// Hold this object on the trusted side for one request. Never accept a
/// replacement evidence set from the caller or from a model.
pub struct Retrieval {
    scope: Scope,
    purpose: String,
    authorize: Arc<Authorize>,
    hits: Vec<Arc<Passage>>,
}

impl Retrieval {
    /// Recheck all selected evidence. Rebuild the result if permissions changed.
    pub fn read(&self, scope: &Scope, purpose: &str) -> Result<Vec<&Passage>> {
        if self.scope != *scope
            || self.purpose != purpose
            || !self
                .hits
                .iter()
                .all(|p| (self.authorize)(scope, purpose, &p.citation))
        {
            return Err(Error::Denied);
        }
        Ok(self.hits.iter().map(AsRef::as_ref).collect())
    }

    /// Resolve distinct citations in the proposed order to the original texts.
    /// Check every candidate again, even those the model did not cite.
    /// Membership does not establish that free-form claims are true.
    pub fn verify(
        &self,
        scope: &Scope,
        purpose: &str,
        proposed: &[Citation],
    ) -> Result<Vec<&Passage>> {
        let allowed = self.read(scope, purpose)?;
        if proposed.is_empty() || proposed.len() > allowed.len() {
            return Err(Error::InvalidOutput);
        }
        let mut seen = BTreeSet::new();
        proposed
            .iter()
            .map(|citation| {
                if !seen.insert(citation) {
                    return Err(Error::InvalidOutput);
                }
                allowed
                    .iter()
                    .copied()
                    .find(|p| &p.citation == citation)
                    .ok_or(Error::InvalidOutput)
            })
            .collect()
    }
}

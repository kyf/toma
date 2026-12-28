//! Host-only review of validated MCP definitions, without registering or calling tools.
use super::{Client, RemoteTool, check_revision};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
};
use tokio::sync::watch;
use toma_core::{Error, Result};

/// Untrusted remote metadata. Do not log it or include it in model history.
#[derive(PartialEq)]
pub struct CatalogEntry {
    pub description: String,
    pub input_schema: Value,
    pub output_schema: Option<Value>,
}

/// Changes to the fields used by Toma, comparing JSON values structurally.
#[derive(Debug, PartialEq, Eq)]
pub enum CatalogChange {
    Added,
    Removed,
    Modified {
        description: bool,
        input_schema: bool,
        output_schema: bool,
    },
}

/// A host-retained baseline. Holds neither executable handles nor a live transport.
pub struct CatalogSnapshot {
    source: Weak<Client>,
    entries: BTreeMap<String, CatalogEntry>,
}

impl CatalogSnapshot {
    /// Validated definitions keyed by fully qualified tool name.
    pub fn entries(&self) -> &BTreeMap<String, CatalogEntry> {
        &self.entries
    }
}

/// One complete scan awaiting host review. Drop to discard its handles.
pub struct CatalogReview {
    snapshot: CatalogSnapshot,
    revision: watch::Receiver<()>,
    tools: Vec<RemoteTool>,
}

impl Client {
    /// Like [Self::refresh], revoke the old handles on first poll. Keep the
    /// new ones private until the host has inspected the complete catalog.
    pub async fn refresh_for_review(self: &Arc<Self>) -> Result<CatalogReview> {
        let (revision, tools) = self.scan().await?;
        let entries = tools
            .iter()
            .map(|tool| {
                (
                    tool.spec.name.clone(),
                    CatalogEntry {
                        description: tool.spec.description.clone(),
                        input_schema: tool.spec.input_schema.clone(),
                        output_schema: tool.output_schema.clone(),
                    },
                )
            })
            .collect();
        check_revision(&revision)?;
        Ok(CatalogReview {
            snapshot: CatalogSnapshot {
                source: Arc::downgrade(self),
                entries,
            },
            revision,
            tools,
        })
    }
}

impl CatalogReview {
    /// Inspect the exact metadata from this scan, even if it has since expired.
    pub fn entries(&self) -> &BTreeMap<String, CatalogEntry> {
        self.snapshot.entries()
    }

    /// Compare with an accepted baseline from this exact client. Order of
    /// discovery is irrelevant. An empty diff conveys no authorization.
    pub fn changes_since(
        &self,
        previous: &CatalogSnapshot,
    ) -> Result<BTreeMap<String, CatalogChange>> {
        if !self.snapshot.source.ptr_eq(&previous.source) {
            return Err(Error::Denied);
        }
        check_revision(&self.revision)?;
        let mut changes = BTreeMap::new();
        for (name, entry) in self.entries() {
            let change = match previous.entries.get(name) {
                None => CatalogChange::Added,
                Some(old) if old == entry => continue,
                Some(old) => CatalogChange::Modified {
                    description: old.description != entry.description,
                    input_schema: old.input_schema != entry.input_schema,
                    output_schema: old.output_schema != entry.output_schema,
                },
            };
            changes.insert(name.clone(), change);
        }
        for name in previous.entries.keys() {
            if !self.entries().contains_key(name) {
                changes.insert(name.clone(), CatalogChange::Removed);
            }
        }
        check_revision(&self.revision)?;
        Ok(changes)
    }

    /// Return the baseline and the exact handles reviewed, without another scan.
    /// The host still selects and registers each permitted tool explicitly.
    pub fn accept(self) -> Result<(CatalogSnapshot, Vec<RemoteTool>)> {
        check_revision(&self.revision)?;
        Ok((self.snapshot, self.tools))
    }
}

//! Host-selected Skill reference text can be reviewed and indexed as data.
//! The model never chooses a path. Loading does not activate a Skill or tool.
use crate::{Citation, Error, KnowledgeBase, Result, Scope, SkillCatalog};
use toma_knowledge::MAX_PASSAGE_BYTES;

fn alias(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

/// An immutable, host-selected snapshot. The original filesystem path is
/// deliberately absent from both the citation and the indexed passage.
pub struct SkillReference {
    citation: Citation,
    text: String,
}

impl SkillReference {
    /// Synchronous. Use at startup on a trusted, immutable catalog.
    /// The version is assigned by the host for these exact bytes.
    pub fn load(
        catalog: &SkillCatalog,
        skill: &str,
        version: &str,
        fragment: &str,
        relative: &str,
    ) -> Result<Self> {
        if !alias(version) || !alias(fragment) {
            return Err(Error::InvalidInput);
        }
        if !relative.starts_with("references/") {
            return Err(Error::Denied);
        }
        // Revalidate the discovered skill's identity and metadata. Use the
        // catalog's existing confined lookup, never direct path concatenation.
        let verified = catalog.load(skill)?;
        let bytes = catalog.read_resource(verified.name(), relative)?;
        if bytes.len() > MAX_PASSAGE_BYTES {
            return Err(Error::InvalidInput);
        }
        let text = String::from_utf8(bytes).map_err(|_| Error::InvalidInput)?;
        if text.trim().is_empty()
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            citation: Citation {
                source: format!("skill:{}", verified.name()),
                version: version.into(),
                fragment: fragment.into(),
            },
            text,
        })
    }

    /// The host must review the exact source, version, text and audience.
    /// KnowledgeBase independently checks current access before disclosure.
    pub fn index(
        &self,
        knowledge: &mut KnowledgeBase,
        scope: &Scope,
        purpose: &str,
        approve: impl FnOnce(&Scope, &str, &Citation, &str) -> bool,
    ) -> Result<()> {
        if !approve(scope, purpose, &self.citation, &self.text) {
            return Err(Error::Denied);
        }
        knowledge.insert(scope, purpose, self.citation.clone(), &self.text)
    }
}

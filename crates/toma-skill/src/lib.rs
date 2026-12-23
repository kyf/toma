//! Load SKILL.md metadata first. Activation returns text, never grants permissions.
mod catalog;
pub use catalog::SkillCatalog;
use serde::Deserialize;
use toma_core::{Error, Result};

#[derive(Deserialize, PartialEq, Eq)]
struct Metadata {
    name: String,
    description: String,
}

pub struct Skill {
    meta: Metadata,
    body: String,
}
impl Skill {
    pub fn parse(source: &str) -> Result<Self> {
        let fail = || Error::Config("invalid SKILL.md".into());
        if source.len() > 1_048_576 {
            return Err(fail());
        }
        let text = source.replace("\r\n", "\n");
        let (yaml, body) = text
            .strip_prefix("---\n")
            .and_then(|t| t.split_once("\n---\n"))
            .ok_or_else(fail)?;
        let meta = Metadata::parse(yaml)?;
        if body.trim().is_empty() {
            return Err(fail());
        }
        Ok(Self {
            meta,
            body: body.trim().into(),
        })
    }
    pub fn name(&self) -> &str {
        &self.meta.name
    }
    pub fn description(&self) -> &str {
        &self.meta.description
    }
    pub fn activate(&self) -> &str {
        &self.body
    }
}

impl Metadata {
    fn parse(yaml: &str) -> Result<Self> {
        let fail = || Error::Config("invalid SKILL.md".into());
        let meta: Metadata = serde_yaml::from_str(yaml).map_err(|_| fail())?;
        let name = &meta.name;
        if !(1..=64).contains(&name.len())
            || name.starts_with('-')
            || name.ends_with('-')
            || name.contains("--")
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || meta.description.trim().is_empty()
            || meta.description.chars().count() > 1024
        {
            return Err(fail());
        }
        Ok(meta)
    }
}

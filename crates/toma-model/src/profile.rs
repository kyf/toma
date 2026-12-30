//! Host restrictions for one deployment. Profiles can only narrow support.
use toma_core::{ContentPart, Error, Result, Turn};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputModality {
    Image,
    Audio,
    Video,
    File,
}
#[derive(Debug, Clone, Default)]
pub struct ModelProfile {
    inputs: Vec<InputModality>,
    tool_limit: usize,
    streaming: bool,
}
impl ModelProfile {
    pub fn text_only() -> Self {
        Self::default()
    }
    pub fn with_input(mut self, input: InputModality) -> Self {
        if !self.inputs.contains(&input) {
            self.inputs.push(input);
        }
        self
    }
    pub fn with_streaming(mut self) -> Self {
        self.streaming = true;
        self
    }
    /// Bound calls per response independently of execution concurrency.
    pub fn with_tools(mut self, limit: usize) -> Result<Self> {
        if !(1..=32).contains(&limit) {
            return Err(Error::Config("invalid tool batch limit".into()));
        }
        self.tool_limit = limit;
        Ok(self)
    }
    pub fn max_calls(&self) -> usize {
        self.tool_limit
    }
    pub fn validate(&self, history: &[Turn], offers_tools: bool, stream: bool) -> Result<()> {
        if (offers_tools && self.tool_limit == 0) || (stream && !self.streaming) {
            return Err(Error::UnsupportedModel);
        }
        for turn in history {
            if let Turn::UserParts(parts) = turn {
                if parts.is_empty() {
                    return Err(Error::InvalidInput);
                }
                for part in parts {
                    let kind = match part {
                        ContentPart::Text(_) => continue,
                        ContentPart::Image { .. } => InputModality::Image,
                        ContentPart::Audio(_) => InputModality::Audio,
                        ContentPart::Video(_) => InputModality::Video,
                        ContentPart::File { .. } => InputModality::File,
                    };
                    if !self.inputs.contains(&kind) {
                        return Err(Error::UnsupportedModel);
                    }
                }
            }
        }
        Ok(())
    }
}

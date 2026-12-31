//! Whole-exchange history windows for a model request.
mod window;
pub use window::{Window, exchange_ends, fit, fit_tokens, validate_tool_steps};
mod evidence;
pub use evidence::{EvidenceRequest, PreparedEvidence};
mod compact;
pub use compact::{ContextStats, bound_text, compact, stats};

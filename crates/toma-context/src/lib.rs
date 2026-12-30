//! Whole-exchange history windows for a model request.
mod window;
pub use window::{Window, fit, fit_tokens};
mod evidence;
pub use evidence::{EvidenceRequest, PreparedEvidence};
mod compact;
pub use compact::{ContextStats, bound_text, compact, stats};

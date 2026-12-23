//! Host-driven notification for durable event inboxes. No background polling.
mod inbox;
pub use inbox::{EventInbox, WakeListener, event_channel};

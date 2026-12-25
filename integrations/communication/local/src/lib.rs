//! Optional local transports. The runtime never opens a pipe on its own.
//! The host chooses a private, access-controlled endpoint per scope.
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{Enqueued, Notification, UnixWakeReceiver, UnixWakeSender};

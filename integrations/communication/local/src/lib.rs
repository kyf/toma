//! Optional local transports and admission control. The runtime never opens a pipe on its own.
//! The host chooses a private, access-controlled endpoint per scope.
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{Enqueued, Notification, UnixWakeReceiver, UnixWakeSender};

#[cfg(target_os = "linux")]
mod quota;
#[cfg(target_os = "linux")]
pub use quota::LinuxInstanceQuota;

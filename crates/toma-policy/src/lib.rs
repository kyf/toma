//! Host policy is checked after the agent allowlist and before any effect.
use toma_core::{Action, Scope};

pub trait Policy: Send + Sync {
    fn allows(&self, scope: &Scope, action: &Action) -> bool;
}
impl<F> Policy for F
where
    F: Fn(&Scope, &Action) -> bool + Send + Sync,
{
    fn allows(&self, scope: &Scope, action: &Action) -> bool {
        self(scope, action)
    }
}

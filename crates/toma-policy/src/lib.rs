//! The host evaluates proposed actions and rechecks them just before dispatch.
//! Functions must be safe to call repeatedly, without side effects. A structured
//! result can be seen first as JSON text and then as its validated typed value.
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

//! Optional stderr backend for executables. An embedded runtime only emits
//! through the standard log facade and never takes over an application's logger.
use log::{LevelFilter, Log, Metadata, Record};
use std::{
    io::{self, Write},
    sync::{Arc, RwLock},
};
use toma_core::{Error, Result};

// Never turn on dependency diagnostics (e.g. HTTP wire tracing) by accident.
const TARGETS: &[&str] = &[
    "toma::runtime",
    "toma::scheduler",
    "toma::plan",
    "toma::model",
    "toma::context",
    "toma::tool",
    "toma::skill",
    "toma::payload",
    "toma::policy",
    "toma::write",
    "toma::sandbox",
    "toma::openai",
    "toma::mcp",
];

struct Filter([LevelFilter; TARGETS.len()]);

fn invalid() -> Error {
    Error::Config("invalid TOMA_LOG filter".into())
}

impl Filter {
    fn parse(spec: &str) -> Result<Self> {
        let mut default = None;
        let mut flow = None;
        let mut overrides = [None; TARGETS.len()];
        for part in spec.split(',') {
            let (slot, level) = match part.split_once('=') {
                None => (&mut default, part),
                Some((module, level)) if module.trim() == "flow" => (&mut flow, level),
                Some((module, level)) => {
                    let name = module.trim();
                    let index = TARGETS
                        .iter()
                        .position(|v| *v == name || v.strip_prefix("toma::") == Some(name))
                        .ok_or_else(invalid)?;
                    (&mut overrides[index], level)
                }
            };
            if slot.is_some() {
                return Err(invalid());
            }
            *slot = Some(level.trim().parse::<LevelFilter>().map_err(|_| invalid())?);
        }
        // Module overrides win irrespective of directive order.
        Ok(Self(std::array::from_fn(|i| {
            let group = match TARGETS[i] {
                "toma::scheduler" | "toma::plan" | "toma::skill" | "toma::tool"
                | "toma::runtime" | "toma::policy" | "toma::model" | "toma::write" => flow,
                _ => None,
            };
            overrides[i]
                .or(group)
                .or(default)
                .unwrap_or(LevelFilter::Off)
        })))
    }
    fn max(&self) -> LevelFilter {
        self.0.iter().copied().max().unwrap_or(LevelFilter::Off)
    }
    fn allows(&self, meta: &Metadata<'_>) -> bool {
        TARGETS
            .iter()
            .position(|name| *name == meta.target())
            .is_some_and(|i| meta.level() <= self.0[i])
    }
}

/// Process-wide control of the opt-in Toma stderr backend.
#[derive(Clone)]
pub struct LogControl(Arc<RwLock<Filter>>);

impl LogControl {
    /// Apply all directives together. A bad directive leaves the old filter intact.
    pub fn reload(&self, spec: &str) -> Result<()> {
        let next = Filter::parse(spec)?;
        let mut current = self.0.write().map_err(|_| Error::Unavailable)?;
        *current = next;
        log::set_max_level(current.max());
        Ok(())
    }
}

impl Log for LogControl {
    fn enabled(&self, meta: &Metadata<'_>) -> bool {
        self.0.read().is_ok_and(|filter| filter.allows(meta))
    }
    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            // A closed diagnostic stream must not turn a business success into a failure.
            let _ = writeln!(
                io::stderr().lock(),
                "level={} target={} {}",
                record.level(),
                record.target(),
                record.args()
            );
        }
    }
    fn flush(&self) {
        let _ = io::stderr().flush();
    }
}

/// Install once at process startup, e.g. "warn,model=debug,skill=trace".
/// Do not call in applications that already own a logger.
pub fn init_logging(spec: &str) -> Result<LogControl> {
    let filter = Filter::parse(spec)?;
    let max = filter.max();
    let control = LogControl(Arc::new(RwLock::new(filter)));
    log::set_boxed_logger(Box::new(control.clone()))
        .map_err(|_| Error::Config("logger already installed".into()))?;
    log::set_max_level(max);
    Ok(control)
}

/// Call once in a binary. With TOMA_LOG unset, leave the global logger untouched.
pub fn init_logging_from_env() -> Result<()> {
    match std::env::var("TOMA_LOG") {
        Ok(spec) => init_logging(&spec).map(|_| ()),
        Err(std::env::VarError::NotPresent) => Ok(()),
        Err(std::env::VarError::NotUnicode(_)) => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::Level;

    fn allowed(f: &Filter, target: &str, level: Level) -> bool {
        f.allows(&Metadata::builder().level(level).target(target).build())
    }

    #[test]
    fn flow_excludes_payload_and_respects_explicit_overrides() {
        for spec in ["flow=trace,tool=off", "tool=off,flow=trace"] {
            let f = Filter::parse(spec).unwrap();
            for name in ["scheduler", "plan", "skill", "runtime", "model"] {
                assert!(allowed(&f, &format!("toma::{name}"), Level::Trace));
            }
            for name in ["tool", "payload", "openai"] {
                assert!(!allowed(&f, &format!("toma::{name}"), Level::Error));
            }
        }
        assert!(Filter::parse("flow=debug,flow=trace").is_err());
    }

    #[test]
    fn overrides_are_exact_and_external_targets_are_always_off() {
        let f = Filter::parse("model=TRACE, warn, toma::tool=off").unwrap();
        assert!(allowed(&f, "toma::model", Level::Trace));
        assert!(allowed(&f, "toma::runtime", Level::Warn));
        assert!(!allowed(&f, "toma::runtime", Level::Info));
        for name in ["toma::tool", "hyper", "toma::model::raw", "toma::unknown"] {
            assert!(!allowed(&f, name, Level::Error));
        }
        assert!(!allowed(
            &Filter::parse("model=debug").unwrap(),
            "toma::runtime",
            Level::Error
        ));
    }

    #[test]
    fn reconfiguration_preserves_previous_filter_on_validation_error() {
        let control = init_logging("error").unwrap();
        assert!(init_logging("debug").is_err());
        for bad in [
            "",
            "warn,info",
            "model=trace,model=off",
            "other=debug",
            "debug,",
            "private-value",
        ] {
            assert!(control.reload(bad).is_err());
            assert_eq!(log::max_level(), LevelFilter::Error);
        }
        control.reload("info,skill=debug").unwrap();
        assert!(log::log_enabled!(target: "toma::skill", Level::Debug));
        assert!(!log::log_enabled!(target: "toma::model", Level::Debug));
        control.reload("off").unwrap();
        assert_eq!(log::max_level(), LevelFilter::Off);
    }
}

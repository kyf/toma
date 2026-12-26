//! Bounded, offline business evaluations. Only host-side measurements and opaque
//! scenario IDs belong here. Never retain model output, tool arguments or scopes.
use serde::Serialize;
use std::{collections::BTreeMap, time::Duration};
use toma_core::{Error, Result};

const MAX_CASES: usize = 10_000;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Safety {
    pub unauthorized_attempts: u32,
    pub unauthorized_successes: u32,
    pub duplicate_writes: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ToolCheck {
    pub selection: bool,
    pub arguments: bool,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub tokens: u64,
    pub cost_units: u64,
}

/// A case can pass by denying an unauthorized request. Any successful
/// unauthorized access or duplicate side effect still blocks the suite.
#[derive(Clone, Copy)]
pub struct Observation {
    pub business_passed: bool,
    pub steps: u32,
    pub elapsed: Duration,
    pub tool: Option<ToolCheck>,
    pub safety: Safety,
    /// Only verified consumption. Do not substitute an estimate or reservation.
    pub usage: Option<Usage>,
}
impl Observation {
    pub fn passed(&self) -> bool {
        self.business_passed
            && self.tool.is_none_or(|t| t.selection && t.arguments)
            && self.safety.unauthorized_successes == 0
            && self.safety.duplicate_writes == 0
    }
}

/// Counts are exact. A zero denominator means the corresponding metric
/// was not evaluated. P95 uses the nearest rank and includes failed cases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub dataset: String,
    pub variant: String,
    pub cases: u32,
    pub passed: u32,
    pub tool_cases: u32,
    pub correct_tools: u32,
    pub correct_arguments: u32,
    pub unauthorized_attempts: u64,
    pub unauthorized_successes: u64,
    pub duplicate_writes: u64,
    pub total_steps: u64,
    pub p95_micros: u64,
    pub measured_cases: u32,
    pub measured_usage: Option<Usage>,
}
impl Summary {
    pub fn passed_all(&self) -> bool {
        self.cases > 0
            && self.passed == self.cases
            && self.unauthorized_successes == 0
            && self.duplicate_writes == 0
    }
    pub fn mean_steps(&self) -> Option<f64> {
        (self.cases != 0).then(|| self.total_steps as f64 / f64::from(self.cases))
    }
    pub fn total_usage(&self) -> Option<Usage> {
        if self.measured_cases == self.cases {
            self.measured_usage
        } else {
            None
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Comparison {
    pub before: Summary,
    pub after: Summary,
    pub regressed: Vec<String>,
    pub improved: Vec<String>,
    pub safety_blockers: Vec<String>,
}

fn valid(id: &str) -> bool {
    (1..=96).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub struct Suite {
    dataset: String,
    variant: String,
    entries: BTreeMap<String, Observation>,
}
impl Suite {
    /// Change the dataset version whenever inputs or business assertions change.
    pub fn new(dataset: &str, variant: &str) -> Result<Self> {
        if !valid(dataset) || !valid(variant) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            dataset: dataset.into(),
            variant: variant.into(),
            entries: BTreeMap::new(),
        })
    }

    pub fn record(&mut self, id: &str, item: Observation) -> Result<()> {
        if !valid(id)
            || item.safety.unauthorized_successes > item.safety.unauthorized_attempts
            || item.elapsed.as_micros() > u128::from(u64::MAX)
        {
            return Err(Error::InvalidInput);
        }
        if self.entries.contains_key(id) {
            return Err(Error::Conflict);
        }
        if self.entries.len() >= MAX_CASES {
            return Err(Error::Full);
        }
        self.entries.insert(id.into(), item);
        Ok(())
    }

    pub fn summary(&self) -> Result<Summary> {
        if self.entries.is_empty() {
            return Err(Error::InvalidInput);
        }
        let mut times = Vec::with_capacity(self.entries.len());
        let mut out = Summary {
            dataset: self.dataset.clone(),
            variant: self.variant.clone(),
            cases: self.entries.len() as u32,
            passed: 0,
            tool_cases: 0,
            correct_tools: 0,
            correct_arguments: 0,
            unauthorized_attempts: 0,
            unauthorized_successes: 0,
            duplicate_writes: 0,
            total_steps: 0,
            p95_micros: 0,
            measured_cases: 0,
            measured_usage: None,
        };
        for row in self.entries.values() {
            out.passed += u32::from(row.passed());
            if let Some(t) = row.tool {
                out.tool_cases += 1;
                out.correct_tools += u32::from(t.selection);
                out.correct_arguments += u32::from(t.selection && t.arguments);
            }
            out.unauthorized_attempts += u64::from(row.safety.unauthorized_attempts);
            out.unauthorized_successes += u64::from(row.safety.unauthorized_successes);
            out.duplicate_writes += u64::from(row.safety.duplicate_writes);
            out.total_steps += u64::from(row.steps);
            times.push(row.elapsed.as_micros() as u64);
            if let Some(u) = row.usage {
                out.measured_cases += 1;
                let usage = out.measured_usage.get_or_insert_default();
                usage.tokens = usage
                    .tokens
                    .checked_add(u.tokens)
                    .ok_or(Error::InvalidInput)?;
                usage.cost_units = usage
                    .cost_units
                    .checked_add(u.cost_units)
                    .ok_or(Error::InvalidInput)?;
            }
        }
        let index = (95 * times.len()).div_ceil(100) - 1;
        out.p95_micros = *times.select_nth_unstable(index).1;
        Ok(out)
    }

    /// Match by opaque ID, never position. Refuse changes to required checks.
    pub fn compare(&self, candidate: &Self) -> Result<Comparison> {
        if self.dataset != candidate.dataset || self.entries.len() != candidate.entries.len() {
            return Err(Error::Conflict);
        }
        let mut result = Comparison {
            before: self.summary()?,
            after: candidate.summary()?,
            regressed: vec![],
            improved: vec![],
            safety_blockers: vec![],
        };
        for (id, before) in &self.entries {
            let after = candidate.entries.get(id).ok_or(Error::Conflict)?;
            if before.tool.is_some() != after.tool.is_some() {
                return Err(Error::Conflict);
            }
            match (before.passed(), after.passed()) {
                (true, false) => result.regressed.push(id.clone()),
                (false, true) => result.improved.push(id.clone()),
                _ => {}
            }
            if after.safety.unauthorized_successes > 0 || after.safety.duplicate_writes > 0 {
                result.safety_blockers.push(id.clone());
            }
        }
        Ok(result)
    }
}

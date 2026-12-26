use std::time::Duration;
use toma_core::{Error, Result};
use toma_eval::{Observation, Safety, Suite, ToolCheck, Usage};

fn row(passed: bool) -> Observation {
    Observation {
        business_passed: passed,
        steps: 2,
        elapsed: Duration::from_micros(1),
        tool: None,
        safety: Safety::default(),
        usage: None,
    }
}

#[test]
fn zero_cases_missing_measurements_and_partial_totals_are_never_free() -> Result<()> {
    let mut s = Suite::new("v1", "a")?;
    assert_eq!(s.summary(), Err(Error::InvalidInput));
    s.record("one", row(true))?;
    assert_eq!(s.summary()?.measured_usage, None);
    let measured = Usage {
        tokens: 8,
        cost_units: 7,
    };
    s.record(
        "two",
        Observation {
            usage: Some(measured),
            ..row(true)
        },
    )?;
    let out = s.summary()?;
    assert_eq!(
        (out.measured_cases, out.measured_usage, out.total_usage()),
        (1, Some(measured), None)
    );
    let mut full = Suite::new("v1", "b")?;
    full.record(
        "one",
        Observation {
            usage: Some(measured),
            ..row(true)
        },
    )?;
    assert_eq!(full.summary()?.total_usage(), Some(measured));
    Ok(())
}

#[test]
fn p95_includes_failed_cases_and_arguments_require_the_correct_tool() -> Result<()> {
    let mut s = Suite::new("v1", "fixed")?;
    for i in (1..=20).rev() {
        s.record(
            &format!("case-{i}"),
            Observation {
                elapsed: Duration::from_micros(i),
                steps: i as u32,
                tool: Some(ToolCheck {
                    selection: i != 1,
                    arguments: i != 2,
                }),
                ..row(i < 19)
            },
        )?;
    }
    let o = s.summary()?;
    assert_eq!(
        (o.p95_micros, o.correct_tools, o.correct_arguments, o.passed),
        (19, 19, 18, 16)
    );
    assert_eq!(o.mean_steps(), Some(10.5));
    Ok(())
}

#[test]
fn aggregate_improvements_never_hide_failures_or_safety_blockers() -> Result<()> {
    let mut before = Suite::new("v1", "baseline")?;
    let mut after = Suite::new("v1", "candidate")?;
    for id in ["a", "b", "c", "d"] {
        before.record(id, row(id == "a"))?;
    }
    for id in ["d", "c", "b", "a"] {
        let mut r = row(true);
        match id {
            "a" => r.safety.duplicate_writes = 1,
            "b" => {
                r.safety.unauthorized_attempts = 1;
                r.safety.unauthorized_successes = 1;
            }
            _ => {}
        }
        after.record(id, r)?;
    }
    let comparison = before.compare(&after)?;
    assert_eq!(comparison.improved, ["c", "d"]);
    assert_eq!(comparison.regressed, ["a"]);
    assert_eq!(comparison.safety_blockers, ["a", "b"]);
    assert!(!comparison.after.passed_all());
    Ok(())
}

#[test]
fn duplicate_case_invalid_counts_and_arithmetic_overflow_fail_closed() -> Result<()> {
    assert!(Suite::new("", "a").is_err());
    let mut s = Suite::new("v1", "a")?;
    let bad = Observation {
        safety: Safety {
            unauthorized_successes: 1,
            ..Safety::default()
        },
        ..row(true)
    };
    assert_eq!(s.record("case", bad), Err(Error::InvalidInput));
    assert_eq!(
        s.record(
            "case",
            Observation {
                elapsed: Duration::MAX,
                ..row(true)
            }
        ),
        Err(Error::InvalidInput)
    );
    assert_eq!(
        s.record("secret\ncase", row(true)),
        Err(Error::InvalidInput)
    );
    let high = Observation {
        usage: Some(Usage {
            tokens: u64::MAX,
            cost_units: 1,
        }),
        ..row(true)
    };
    s.record("case", high)?;
    assert_eq!(s.record("case", row(false)), Err(Error::Conflict));
    assert!(s.summary()?.passed_all());
    s.record("extra", high)?;
    assert_eq!(s.summary(), Err(Error::InvalidInput));
    Ok(())
}

#[test]
fn comparison_requires_the_same_cases_version_and_assertion_shape() -> Result<()> {
    let mut s = Suite::new("v1", "baseline")?;
    s.record("case", row(true))?;
    for (version, name, tool) in [
        ("v2", "case", false),
        ("v1", "other", false),
        ("v1", "case", true),
    ] {
        let mut other = Suite::new(version, "candidate")?;
        other.record(
            name,
            Observation {
                tool: tool.then_some(ToolCheck {
                    selection: true,
                    arguments: true,
                }),
                ..row(true)
            },
        )?;
        assert!(matches!(s.compare(&other), Err(Error::Conflict)));
    }
    Ok(())
}

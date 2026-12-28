//! Compare receipt validation to concrete inbox histories, without using the
//! validator's arithmetic to determine which histories are possible.
use serde_json::json;
use std::collections::HashSet;
use toma_core::Scope;
use toma_storage::{
    InstanceCommand::{self, *},
    InstanceKey, InstanceState, OutboxState,
};

fn key() -> InstanceKey {
    InstanceKey::new(Scope::new("org", "user", "dialog").unwrap(), "desk").unwrap()
}

fn initial() -> InstanceState {
    InstanceState::advance(
        &key(),
        None,
        0,
        Create {
            name: "desk".into(),
            version: "v1".into(),
            expires_at_ms: 1000,
            steps: 30,
            max_pairs: 1,
        },
    )
    .unwrap()
}

fn step(state: &InstanceState, change: InstanceCommand) -> InstanceState {
    InstanceState::advance(&key(), Some(state), state.revision(), change).unwrap()
}

fn park(state: &InstanceState) -> InstanceState {
    // Unsuccessful turns retain receipts but no transcript.
    step(
        state,
        Park {
            remaining: state.remaining(),
            max_pairs: 1,
            exchange: None,
        },
    )
}

fn matches(state: &InstanceState, receipts: &[(&str, u64)]) -> bool {
    let entries: Vec<_> = receipts.iter().map(|(id, at)| json!({
        "id": id, "expires_at_ms": 900, "input": null, "status": {"Enqueued": {"revision": at}}
    })).collect();
    let doc = json!({
        "format": 1, "key": key().encoded().unwrap(), "template": {"name":"desk", "version":"v1"},
        "revision": entries.len() * 2, "entries": entries
    });
    OutboxState::decode(&key(), &serde_json::to_vec(&doc).unwrap())
        .is_ok_and(|record| record.belongs_to(&key(), state).unwrap())
}

#[test]
fn only_admission_pairs_reachable_in_some_history_are_accepted() {
    let mut possible = HashSet::new();
    let mut canonical = None;
    // All interleavings of two direct turns and three inbox events. The
    // middle event was enqueued directly, so it has no outbox receipt.
    for first in 0..4 {
        for second in first + 1..5 {
            let mut state = initial();
            let mut ids = ["a", "manual", "b"].into_iter();
            let mut admitted = Vec::new();
            for i in 0..5 {
                if i == first || i == second {
                    state = park(&step(&state, Claim));
                } else {
                    let id = ids.next().unwrap();
                    state = step(&state, InstanceCommand::enqueue(id, "event").unwrap());
                    admitted.push(state.revision());
                    state = park(&step(&state, ClaimEvent { id: id.into() }));
                }
            }
            if let Some(ref prior) = canonical {
                assert_eq!(prior, &state);
            }
            canonical = Some(state);
            possible.insert((admitted[0], admitted[2]));
        }
    }
    let state = canonical.unwrap();
    assert_eq!(possible.len(), 6);
    for a in 1..=state.revision() + 1 {
        for b in 1..=state.revision() + 1 {
            // Staging order need not match transfer order.
            assert_eq!(
                matches(&state, &[("b", b), ("a", a)]),
                possible.contains(&(a, b)),
                "a={a}, b={b}"
            );
        }
    }
    assert!(!matches(&state, &[("absent", 2)]));
    assert!(!matches(&state, &[("a", u64::MAX)]));
}

#[test]
fn a_pending_or_closed_event_has_an_exact_admission_revision() {
    let state = park(&step(&initial(), Claim));
    let queued = step(&state, InstanceCommand::enqueue("a", "event").unwrap());
    let claimed = step(&queued, ClaimEvent { id: "a".into() });
    let withdrawn = step(&queued, Close);
    let interrupted = step(
        &claimed,
        CloseInterrupted {
            actor: "operator".into(),
            evidence: "review".into(),
            reviewed_at_ms: 15,
        },
    );
    for state in [&queued, &claimed, &withdrawn, &interrupted] {
        for rev in 2..=state.revision() {
            assert_eq!(matches(state, &[("a", rev)]), rev == queued.revision());
        }
    }
}

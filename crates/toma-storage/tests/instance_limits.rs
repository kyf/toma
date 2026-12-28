use serde_json::{Value, json};
use toma_core::{Error, Scope};
use toma_storage::{
    Exchange,
    InstanceCommand::{self, *},
    InstanceKey, InstanceState, MAX_CHECKPOINT_BYTES,
};

fn key() -> InstanceKey {
    InstanceKey::new(Scope::new("org", "reader", "desk").unwrap(), "assistant").unwrap()
}

fn step(state: &InstanceState, change: InstanceCommand) -> toma_core::Result<InstanceState> {
    InstanceState::advance(&key(), Some(state), state.revision(), change)
}

fn park(state: &InstanceState, n: usize) -> toma_core::Result<InstanceState> {
    step(
        state,
        Park {
            remaining: state.remaining() - 1,
            max_pairs: 1,
            exchange: Some(Exchange {
                user: "body".into(),
                answer: json!("x".repeat(n)),
            }),
        },
    )
}

// Arrange for the next claim to cross from revision 9 to 10 on both paths.
fn before_last_park(queued: bool) -> InstanceState {
    let mut state = InstanceState::advance(
        &key(),
        None,
        0,
        Create {
            name: "desk".into(),
            version: "v1".into(),
            expires_at_ms: u64::MAX,
            steps: 20,
            max_pairs: 1,
        },
    )
    .unwrap();
    if queued {
        state = step(&state, InstanceCommand::enqueue("old", "body").unwrap()).unwrap();
        state = park(&step(&state, ClaimEvent { id: "old".into() }).unwrap(), 0).unwrap();
    }
    while state.revision() < 6 {
        state = park(&step(&state, Claim).unwrap(), 0).unwrap();
    }
    step(&state, Claim).unwrap()
}

fn enqueue(state: &InstanceState, n: usize) -> toma_core::Result<InstanceState> {
    step(
        state,
        InstanceCommand::enqueue("incoming", &format!("\0{}", "a".repeat(n))).unwrap(),
    )
}

fn check_round_trip(state: &InstanceState) {
    let mut bytes = state.encode().unwrap();
    assert_eq!(&InstanceState::decode(&key(), &bytes).unwrap(), state);
    let mut invalid: Value = serde_json::from_slice(&bytes).unwrap();
    bytes.resize(MAX_CHECKPOINT_BYTES, b' ');
    assert_eq!(&InstanceState::decode(&key(), &bytes).unwrap(), state);
    bytes.push(b' ');
    assert_eq!(
        InstanceState::decode(&key(), &bytes).unwrap_err(),
        Error::Storage
    );

    let answer = &mut invalid["history"][0]["answer"];
    *answer = json!(format!("{}x", answer.as_str().unwrap()));
    let forged = serde_json::to_vec(&invalid).unwrap();
    assert!(forged.len() < MAX_CHECKPOINT_BYTES);
    assert_eq!(
        InstanceState::decode(&key(), &forged).unwrap_err(),
        Error::Storage
    );
}

#[test]
fn sleeping_reserve_survives_direct_claim() {
    let old = before_last_park(false);
    let limit = MAX_CHECKPOINT_BYTES - 64;
    let padding = limit - park(&old, 0).unwrap().encode().unwrap().len();
    let state = park(&old, padding).unwrap();
    assert_eq!(state.revision(), 9);
    assert_eq!(state.encode().unwrap().len(), limit);
    assert_eq!(park(&old, padding + 1).unwrap_err(), Error::ContextLimit);
    let active = step(&state, Claim).unwrap();
    assert_eq!(active.revision(), 10);
    assert!(active.encode().unwrap().len() > limit);
    check_round_trip(&active);
    check_round_trip(&state);
}

#[test]
fn queued_reserve_survives_event_claim() {
    let old = before_last_park(true);
    let limit = MAX_CHECKPOINT_BYTES - 256;
    let base = enqueue(&park(&old, 0).unwrap(), 0)
        .unwrap()
        .encode()
        .unwrap()
        .len();
    let state = park(&old, limit - base).unwrap();
    let queued = enqueue(&state, 0).unwrap();
    assert_eq!(queued.revision(), 9);
    assert_eq!(queued.encode().unwrap().len(), limit);
    assert_eq!(enqueue(&state, 1).unwrap_err(), Error::ContextLimit);
    let active = step(
        &queued,
        ClaimEvent {
            id: "incoming".into(),
        },
    )
    .unwrap();
    assert_eq!(active.revision(), 10);
    assert!(active.encode().unwrap().len() > limit);
    check_round_trip(&active);
    check_round_trip(&queued);
}

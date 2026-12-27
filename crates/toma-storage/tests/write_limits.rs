use serde_json::{Value, json};
use toma_core::{Error, Scope, ToolCall};
use toma_storage::{MAX_CHECKPOINT_BYTES, RunKey, RunState, Transition::*, WriteIntent};

#[test]
fn decode_enforces_submission_reserve_at_every_phase() {
    let key = RunKey::new(Scope::new("a", "b", "c").unwrap(), "i", "t", "r").unwrap();
    let mut intent = WriteIntent {
        agent: "desk".into(),
        definition_version: "v1".into(),
        tool_version: "v1".into(),
        call: ToolCall {
            id: "one".into(),
            name: "record".into(),
            arguments: json!({"memo":""}),
        },
        expires_at_ms: 30,
    };
    let base = RunState::advance(&key, None, 0, Submit(intent.clone()))
        .unwrap()
        .encode()
        .unwrap();
    let padding = MAX_CHECKPOINT_BYTES - 4096 - base.len();
    intent.call.arguments["memo"] = json!("x".repeat(padding));
    let mut state = RunState::advance(&key, None, 0, Submit(intent.clone())).unwrap();
    assert_eq!(state.encode().unwrap().len(), MAX_CHECKPOINT_BYTES - 4096);
    intent.call.arguments["memo"] = json!("x".repeat(padding + 1));
    assert_eq!(
        RunState::advance(&key, None, 0, Submit(intent)).unwrap_err(),
        Error::InvalidInput
    );
    let mut transitions = [
        Approve {
            actor: "\\".repeat(256),
        },
        ReserveWrite,
        Complete {
            receipt: "\"".repeat(256),
        },
    ]
    .into_iter();
    loop {
        let bytes = state.encode().unwrap();
        let restored = RunState::decode(&key, &bytes).unwrap();
        assert_eq!(restored.revision(), state.revision());
        let mut invalid: Value = serde_json::from_slice(&bytes).unwrap();
        invalid["changes"][0]["Submit"]["call"]["arguments"]["memo"] =
            json!("x".repeat(padding + 1));
        let invalid = serde_json::to_vec(&invalid).unwrap();
        assert_eq!(invalid.len(), bytes.len() + 1);
        assert!(invalid.len() < MAX_CHECKPOINT_BYTES);
        assert_eq!(
            RunState::decode(&key, &invalid).unwrap_err(),
            Error::Storage
        );
        let Some(change) = transitions.next() else {
            break;
        };
        state = RunState::advance(&key, Some(&restored), restored.revision(), change).unwrap();
    }
}

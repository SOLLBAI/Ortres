//! `device.easAccount` and `device.simlockIdentity` against Node's recorded answers.

use pretty_assertions::assert_eq;

use std::path::Path;

use super::*;
use crate::device_simlock_identity;

/// The cases of `method` with what Node answered.
pub(crate) fn golden_cases(method: &str) -> Vec<(Value, Value)> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden");
    let read = |file: &str| std::fs::read_to_string(folder.join(method).join(file)).unwrap();
    let cases: Vec<Value> = serde_json::from_str(&read("cases.json")).unwrap();
    let node = read("node.ndjson");
    let lines: Vec<Value> = node
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(cases.len(), lines.len());
    let pairs: Vec<_> = cases.into_iter().zip(lines).collect();
    assert!(
        pairs
            .iter()
            .all(|(case, line)| case["name"] == line["name"])
    );
    pairs
}

#[test]
fn forwards_what_does_not_decode_to_itself() {
    let reference = json!({ "provider": "op", "reference": "op://a/b" });
    for payload in [
        json!(null),
        json!({ "hostId": "" }),
        json!({ "hostId": " a" }),
        json!({ "hostId": "a".repeat(129) }),
        json!({ "hostId": null }),
        json!({ "other": "a" }),
    ] {
        assert!(!is_valid_input(&payload), "{payload}");
        assert!(
            !device_simlock_identity::is_valid_input(&payload),
            "{payload}"
        );
    }
    assert!(!is_valid_input(&json!({ "accessToken": reference })));
    let payload = json!({ "agentToken": reference });
    assert!(!device_simlock_identity::is_valid_input(&payload));
    let payload = json!({ "gatewayUrl": "https://pool.test " });
    assert!(!device_simlock_identity::is_valid_input(&payload));
}

//! Clients write a field that was given as `undefined` as `null`, and Node's schemas read that as
//! a missing field. The handlers here know the missing field only.
//!
//! `packages/contracts/scripts/rust-optional-fields.ts` writes the table from those schemas.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde_json::Value;

/// By method, the paths of the fields that may be missing but not null. `[]` is each item of an
/// array, `{}` each value of a record, and `~children` this node and all below it.
static PATHS: LazyLock<HashMap<String, Vec<String>>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("optional_fields.json")).unwrap_or_default()
});

pub(super) fn drop_nulls(message: &mut Value) {
    if message["_tag"] != "Request" {
        return;
    }
    let Some(paths) = message["tag"].as_str().and_then(|tag| PATHS.get(tag)) else {
        return;
    };
    // `null` clears the profile in `thread.metadata.update`, so the table leaves it out.
    let creates = message["tag"] == "orchestration.dispatchCommand"
        && message["payload"]["type"] == "thread.create";
    let Some(payload) = message.get_mut("payload") else {
        return;
    };
    for path in paths {
        drop_at(payload, path);
    }
    if creates {
        drop_at(payload, "agentProfileId");
    }
}

fn drop_at(value: &mut Value, path: &str) {
    let Some((step, rest)) = path.split_once('.') else {
        if let Value::Object(fields) = value
            && fields.get(path).is_some_and(Value::is_null)
        {
            fields.shift_remove(path);
        }
        return;
    };
    match (step, value) {
        ("[]", Value::Array(items)) => items.iter_mut().for_each(|item| drop_at(item, rest)),
        ("{}", Value::Object(fields)) => fields.values_mut().for_each(|field| drop_at(field, rest)),
        ("~children", node) => {
            drop_at(node, rest);
            if let Some(Value::Array(children)) = node.get_mut("children") {
                children.iter_mut().for_each(|child| drop_at(child, path));
            }
        }
        (step, Value::Object(fields)) => {
            if let Some(field) = fields.get_mut(step) {
                drop_at(field, rest);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn leaves_what_nodes_schemas_make_of_a_request() {
        assert!(PATHS.len() > 100);
        let cases: Value =
            serde_json::from_str(include_str!("optional_fields_cases.json")).unwrap();
        for case in cases.as_array().unwrap() {
            let mut message =
                json!({ "_tag": "Request", "tag": case["tag"], "payload": case["sent"] });
            drop_nulls(&mut message);
            assert_eq!(message["payload"], case["taken"], "{}", case["tag"]);
        }
    }

    #[test]
    fn leaves_other_messages_and_unknown_methods_alone() {
        for message in [
            json!({ "_tag": "Ack", "tag": "vcs.listRefs", "payload": { "query": null } }),
            json!({ "_tag": "Request", "tag": "a.b", "payload": { "query": null } }),
            json!({ "_tag": "Request", "tag": "vcs.listRefs", "payload": null }),
            json!({ "_tag": "Request", "tag": "vcs.listRefs" }),
        ] {
            let mut after = message.clone();
            drop_nulls(&mut after);
            assert_eq!(after, message);
        }
    }
}

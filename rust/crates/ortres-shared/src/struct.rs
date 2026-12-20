#![allow(dead_code)]

//! Port of `packages/shared/src/Struct.ts`.

use serde_json::Value;

/// `DeepPartial<T>` (TypeScript conditional type; JSON values model it here).
pub type DeepPartial<T> = T;

/// `deepMerge`: object values are merged recursively; a non-object on either side returns `patch`.
pub fn deep_merge(current: Value, patch: DeepPartial<Value>) -> Value {
    match (current, patch) {
        (Value::Object(mut next), Value::Object(patch_map)) => {
            for (key, value) in patch_map {
                let merged = match (next.get(&key), &value) {
                    (Some(Value::Object(existing)), Value::Object(value_object)) => deep_merge(
                        Value::Object(existing.clone()),
                        Value::Object(value_object.clone()),
                    ),
                    _ => value.clone(),
                };
                next.insert(key, merged);
            }
            Value::Object(next)
        }
        (_, patch) => patch,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merges_nested_objects_and_replaces_other_values() {
        let current = json!({"a": 1, "b": {"x": 1, "y": 2}, "c": 3});
        let patch = json!({"b": {"y": 4, "z": 5}, "c": 6, "d": null});
        assert_eq!(
            deep_merge(current, patch),
            json!({"a": 1, "b": {"x": 1, "y": 4, "z": 5}, "c": 6, "d": null})
        );
        assert_eq!(deep_merge(json!({"a": 1}), json!(5)), json!(5));
        assert_eq!(deep_merge(json!(5), json!({"a": 1})), json!({"a": 1}));
    }
}

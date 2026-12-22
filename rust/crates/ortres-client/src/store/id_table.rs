//! `contracts/src/orchestrationV2IdTable.ts`: a response sent with `compactIds` holds each id
//! once in `ids`, and its records hold indexes into that list.

use serde_json::Value;

/// Puts the ids back. `container` names the member that holds the records, `None` when they sit
/// at the top level.
pub(super) fn expand(response: &mut Value, container: Option<&str>) {
    let Some(Value::Array(ids)) = response
        .as_object_mut()
        .and_then(|members| members.shift_remove("ids"))
    else {
        return;
    };
    let target = match container {
        Some(key) => response.get_mut(key),
        None => Some(response),
    };
    let Some(Value::Object(members)) = target else {
        return;
    };
    for member in members.values_mut() {
        match member {
            Value::Array(records) => {
                for record in records {
                    expand_record(record, &ids);
                }
            }
            record => expand_record(record, &ids),
        }
    }
}

fn expand_record(record: &mut Value, ids: &[Value]) {
    let Value::Object(fields) = record else {
        return;
    };
    let resolve = |value: &mut Value| {
        if value.is_number() {
            *value = value
                .as_u64()
                .and_then(|index| ids.get(usize::try_from(index).ok()?))
                .cloned()
                .unwrap_or_default();
        }
    };
    for (key, value) in fields {
        if key == "id" || key.ends_with("Id") {
            resolve(value);
        } else if key.ends_with("Ids") {
            if let Value::Array(entries) = value {
                entries.iter_mut().for_each(resolve);
            }
        } else if key == "item" {
            expand_record(value, ids);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn puts_ids_back_on_records_and_nested_items_only() {
        let mut page = json!({
            "ids": ["a", "b"],
            "nextCursor": null,
            "items": [{"sourceItemId": 1, "position": 0, "item": {"id": 1, "ordinal": 1, "childIds": [0, 1], "data": {"id": 0}}}],
        });
        expand(&mut page, None);
        assert_eq!(
            page,
            json!({
                "nextCursor": null,
                "items": [{"sourceItemId": "b", "position": 0, "item": {"id": "b", "ordinal": 1, "childIds": ["a", "b"], "data": {"id": 0}}}],
            })
        );
        let mut snapshot =
            json!({"ids": ["t"], "snapshotSequence": 0, "projection": {"thread": {"id": 0}}});
        expand(&mut snapshot, Some("projection"));
        assert_eq!(snapshot["projection"]["thread"]["id"], "t");
    }
}

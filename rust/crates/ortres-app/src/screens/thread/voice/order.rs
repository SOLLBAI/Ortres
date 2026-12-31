//! The saved order of microphones (`microphoneOrder.ts`): recording uses the first one that is
//! connected. The system default is an entry of the order with an empty id.

use serde_json::{Value, json};

/// One entry: the device's id, empty for the system default, and its name.
pub type Entry = (String, String);

/// The saved order with exactly one system default.
pub fn read(preferences: &Value) -> Vec<Entry> {
    let mut order: Vec<Entry> = Vec::new();
    for entry in preferences["voiceMicrophones"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let id = entry["deviceId"].as_str().unwrap_or_default().to_owned();
        let label = entry["label"].as_str().unwrap_or_default().to_owned();
        if !order.iter().any(|(held, _)| *held == id) {
            order.push((id, label));
        }
    }
    if !order.iter().any(|(id, _)| id.is_empty()) {
        order.push((String::new(), String::new()));
    }
    order
}

/// Adds the devices seen for the first time directly below the system default and refreshes names.
pub fn remember(order: &mut Vec<Entry>, devices: &[Entry]) -> bool {
    let default = order.iter().position(|(id, _)| id.is_empty());
    let mut insert_at = default.map_or(0, |at| at + 1);
    let mut changed = false;
    for (id, label) in devices {
        if let Some((_, held)) = order.iter_mut().find(|(held, _)| held == id) {
            if held != label {
                held.clone_from(label);
                changed = true;
            }
            continue;
        }
        order.insert(insert_at.min(order.len()), (id.clone(), label.clone()));
        insert_at += 1;
        changed = true;
    }
    changed
}

/// The id to record from, empty for the system default.
pub fn preferred(order: &[Entry], devices: &[Entry]) -> String {
    order
        .iter()
        .find(|(id, _)| id.is_empty() || devices.iter().any(|(held, _)| held == id))
        .map(|(id, _)| id.clone())
        .unwrap_or_default()
}

/// The preference that holds the order.
pub fn value(order: &[Entry]) -> Value {
    let entries = order.iter().map(|(id, label)| {
        if id.is_empty() {
            json!({ "kind": "default" })
        } else {
            json!({ "kind": "device", "deviceId": id, "label": label })
        }
    });
    entries.collect()
}

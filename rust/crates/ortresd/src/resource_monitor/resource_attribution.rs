#![allow(dead_code)]
//! Resource attribution, ported from
//! `apps/server/src/resourceMonitor/ResourceAttribution.ts`.

use std::time::UNIX_EPOCH;

use tokio::sync::Mutex;

/// `ResourceAttributionRecord`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResourceAttributionRecord {
    pub component: String,
    pub operation: String,
    pub logical_read_bytes: Option<f64>,
    pub logical_write_bytes: Option<f64>,
    pub count: Option<f64>,
    pub duration_ms: Option<f64>,
}

/// `ResourceAttributionEntry` from `packages/contracts`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceAttributionEntry {
    pub component: String,
    pub operation: String,
    pub logical_read_bytes: f64,
    pub logical_write_bytes: f64,
    pub count: f64,
    pub duration_ms: f64,
}

/// `ResourceAttributionSnapshot` from `packages/contracts`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceAttributionSnapshot {
    pub read_at: String,
    pub entries: Vec<ResourceAttributionEntry>,
}

/// `ResourceAttribution`.
pub struct ResourceAttribution {
    entries: Mutex<Vec<(String, ResourceAttributionEntry)>>,
}

fn key(input: &ResourceAttributionRecord) -> String {
    format!("{}\u{0000}{}", input.component, input.operation)
}

fn non_negative_integer(value: Option<f64>, fallback: f64) -> f64 {
    let Some(value) = value else {
        return fallback;
    };
    if !value.is_finite() {
        return 0.0;
    }
    value.round().max(0.0)
}

impl ResourceAttribution {
    /// `record`: adds the input's counters to the entry for its component and operation.
    pub async fn record(&self, input: ResourceAttributionRecord) {
        let entry_key = key(&input);
        let mut entries = self.entries.lock().await;
        let existing = entries
            .iter()
            .find(|(existing_key, _)| existing_key == &entry_key)
            .map(|(_, entry)| entry.clone());
        let (read, write, count, duration) = match existing {
            Some(entry) => (
                entry.logical_read_bytes,
                entry.logical_write_bytes,
                entry.count,
                entry.duration_ms,
            ),
            None => (0.0, 0.0, 0.0, 0.0),
        };
        let updated = ResourceAttributionEntry {
            component: input.component.clone(),
            operation: input.operation.clone(),
            logical_read_bytes: read + non_negative_integer(input.logical_read_bytes, 0.0),
            logical_write_bytes: write + non_negative_integer(input.logical_write_bytes, 0.0),
            count: count + non_negative_integer(input.count, 1.0),
            duration_ms: duration + non_negative_integer(input.duration_ms, 0.0),
        };
        if let Some((_, entry)) = entries
            .iter_mut()
            .find(|(existing_key, _)| existing_key == &entry_key)
        {
            *entry = updated;
        } else {
            entries.push((entry_key, updated));
        }
    }

    /// `snapshot`: the entries sorted by logical write bytes, largest first.
    pub async fn snapshot(&self) -> ResourceAttributionSnapshot {
        let read_at_millis = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as f64)
            .unwrap_or(0.0);
        let read_at = crate::iso::format(read_at_millis).unwrap_or_default();
        let entries = self.entries.lock().await;
        let mut values: Vec<ResourceAttributionEntry> =
            entries.iter().map(|(_, entry)| entry.clone()).collect();
        values.sort_by(|left, right| {
            right
                .logical_write_bytes
                .partial_cmp(&left.logical_write_bytes)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        ResourceAttributionSnapshot {
            read_at,
            entries: values,
        }
    }
}

/// `make`.
pub fn make() -> ResourceAttribution {
    ResourceAttribution {
        entries: Mutex::new(Vec::new()),
    }
}

/// `layer`.
pub fn layer() -> ResourceAttribution {
    make()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn input(
        component: &str,
        operation: &str,
        read: Option<f64>,
        write: Option<f64>,
        count: Option<f64>,
        duration: Option<f64>,
    ) -> ResourceAttributionRecord {
        ResourceAttributionRecord {
            component: component.to_owned(),
            operation: operation.to_owned(),
            logical_read_bytes: read,
            logical_write_bytes: write,
            count,
            duration_ms: duration,
        }
    }

    #[tokio::test]
    async fn key_combines_component_and_operation() {
        let service = make();
        assert_eq!(key(&input("a", "b", None, None, None, None)), "a\u{0000}b");
        service
            .record(input("a", "b", Some(1.0), Some(2.0), Some(1.0), Some(3.0)))
            .await;
        service
            .record(input("a", "b", Some(4.0), Some(5.0), Some(1.0), Some(6.0)))
            .await;
        service
            .record(input("a", "c", Some(7.0), Some(8.0), Some(1.0), Some(9.0)))
            .await;
        service
            .record(input(
                "b",
                "b",
                Some(10.0),
                Some(11.0),
                Some(1.0),
                Some(12.0),
            ))
            .await;
        let snapshot = service.snapshot().await;
        assert_eq!(snapshot.entries.len(), 3);
        let ab = snapshot
            .entries
            .iter()
            .find(|entry| entry.component == "a" && entry.operation == "b")
            .expect("a/b");
        assert_eq!(ab.logical_read_bytes, 5.0);
        assert_eq!(ab.logical_write_bytes, 7.0);
    }

    #[tokio::test]
    async fn record_uses_fallbacks_when_values_are_undefined() {
        let service = make();
        service
            .record(input("component", "operation", None, None, None, None))
            .await;
        let snapshot = service.snapshot().await;
        assert_eq!(
            snapshot.entries,
            vec![ResourceAttributionEntry {
                component: "component".to_owned(),
                operation: "operation".to_owned(),
                logical_read_bytes: 0.0,
                logical_write_bytes: 0.0,
                count: 1.0,
                duration_ms: 0.0,
            }]
        );
    }

    #[tokio::test]
    async fn record_zeroes_non_finite_values() {
        let service = make();
        service
            .record(input(
                "component",
                "operation",
                Some(f64::NAN),
                Some(f64::INFINITY),
                Some(f64::NEG_INFINITY),
                Some(f64::NAN),
            ))
            .await;
        let entry = service.snapshot().await.entries.remove(0);
        assert_eq!(entry.logical_read_bytes, 0.0);
        assert_eq!(entry.logical_write_bytes, 0.0);
        assert_eq!(entry.count, 0.0);
        assert_eq!(entry.duration_ms, 0.0);
    }

    #[tokio::test]
    async fn record_clamps_negatives_and_rounds_fractions() {
        let service = make();
        service
            .record(input(
                "component",
                "operation",
                Some(-5.2),
                Some(2.6),
                Some(2.5),
                Some(0.4),
            ))
            .await;
        let entry = service.snapshot().await.entries.remove(0);
        assert_eq!(entry.logical_read_bytes, 0.0);
        assert_eq!(entry.logical_write_bytes, 3.0);
        assert_eq!(entry.count, 3.0);
        assert_eq!(entry.duration_ms, 0.0);
    }

    #[tokio::test]
    async fn snapshot_sorts_by_logical_write_bytes_descending_and_stably() {
        let service = make();
        service
            .record(input("first", "op", None, Some(10.0), None, None))
            .await;
        service
            .record(input("high", "op", None, Some(30.0), None, None))
            .await;
        service
            .record(input("middle", "op", None, Some(20.0), None, None))
            .await;
        service
            .record(input("high-tie", "op", None, Some(30.0), None, None))
            .await;
        let snapshot = service.snapshot().await;
        let components: Vec<&str> = snapshot
            .entries
            .iter()
            .map(|entry| entry.component.as_str())
            .collect();
        assert_eq!(components, vec!["high", "high-tie", "middle", "first"]);
    }

    #[tokio::test]
    async fn snapshot_reads_the_current_time_as_iso() {
        let service = layer();
        let snapshot = service.snapshot().await;
        assert!(crate::iso::parse(&snapshot.read_at).is_some());
        assert!(snapshot.entries.is_empty());
    }
}

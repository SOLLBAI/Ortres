//! `layerCountedIds` of `rust/fixtures/golden/orchestrator/world.mts`.

use std::collections::HashMap;
use std::sync::Mutex;

/// Ids that count, in place of the random ones of `server_id_allocator::allocate`. The count is per
/// id without it, so the ids of one command do not depend on what other threads did meanwhile.
#[derive(Default)]
pub struct CountedIds(Mutex<HashMap<String, u64>>);

impl CountedIds {
    /// The id to use in place of `allocated`, with a count where its random part was.
    /// `checkpoint_scope` and `checkpoint` have no random part, so they stay as allocated.
    pub fn count(&self, allocated: &str) -> String {
        let (prefix, _) = allocated.rsplit_once(':').unwrap();
        let mut counts = self.0.lock().unwrap();
        let count = counts.entry(prefix.to_owned()).or_default();
        *count += 1;
        format!("{prefix}:{count}")
    }
}

#[test]
fn counts_each_id_without_its_random_part() {
    use ortres_provider::provider_core::server_id_allocator::allocate;

    let ids = CountedIds::default();
    let event = |thread_id, command_id| {
        ids.count(&allocate::event(allocate::EventInput {
            thread_id: Some(thread_id),
            command_id: Some(command_id),
            ..Default::default()
        }))
    };
    assert_eq!(event("a", "send:1"), "event:thread:a:command:send%3A1:1");
    assert_eq!(event("b", "send:1"), "event:thread:b:command:send%3A1:1");
    assert_eq!(event("a", "send:1"), "event:thread:a:command:send%3A1:2");
}

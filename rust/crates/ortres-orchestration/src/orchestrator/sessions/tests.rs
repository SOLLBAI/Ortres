#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::json;

use crate::orchestrator::helpers::list;
use crate::orchestrator::stop::test_fixture::{
    CODEX_SESSION, Fault, break_session, finished, finished_by_claude,
};
use crate::orchestrator::world::World;

/// A failed probe cannot confirm that the work ended, so the session is not detached. The threads
/// of codex share a session, which is asked per thread; a session of claude is asked as a whole.
#[tokio::test]
async fn a_failed_probe_counts_as_background_work() {
    for shared in [true, false] {
        let mut world = World::new().await;
        let session_id = if shared {
            finished(&world, "a").await;
            CODEX_SESSION.to_owned()
        } else {
            finished_by_claude(&world).await.1
        };
        let projection = world.projection("a").await;
        let session = &list(&projection, "providerSessions")[0];
        assert_eq!(session["id"], json!(session_id));
        let provider_threads = list(&projection, "providerThreads");
        for (fault, expected) in [(None, false), (Some(Fault::Probe), true)] {
            if let Some(fault) = fault {
                break_session(&mut world, &session_id, fault).await;
            }
            let orchestrator = &world.orchestrator.orchestrator;
            let works = orchestrator.session_has_background_work(session, provider_threads);
            assert_eq!(works.await, expected, "shared: {shared}");
        }
    }
}

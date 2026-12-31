//! What a followed thread says about its runs, for the rules of a team.

use std::sync::Arc;

use ortres_client::store::{Row, ThreadState, ThreadStatus};
use ortres_shared::team_runtime::runtime::Session;
use ortres_shared::team_runtime::turn::View;
use serde::Deserialize;

/// Whether a run may have started or ended since `seen`. An answer that still streams is no news:
/// reading the whole thread for each of its pieces would cost much and change nothing.
pub fn has_news(seen: Option<&ThreadState>, now: &ThreadState) -> bool {
    let Some(new) = now
        .projection
        .as_ref()
        .filter(|_| now.status == ThreadStatus::Live)
    else {
        return false;
    };
    let Some(old) = seen.and_then(|seen| seen.projection.as_ref()) else {
        return true;
    };
    if !Arc::ptr_eq(&old.runs, &new.runs) || !old.thread.is(&new.thread) {
        return true;
    }
    let works = new.runs.iter().any(|run| {
        matches!(
            run.str("status"),
            Some("preparing" | "starting" | "running" | "waiting")
        )
    });
    !works
        && (!Arc::ptr_eq(&old.messages, &new.messages)
            || !Arc::ptr_eq(&old.turn_items, &new.turn_items))
}

fn decoded<'a, T: Deserialize<'a>>(rows: &'a [Row]) -> Vec<T> {
    rows.iter()
        .filter_map(|row| T::deserialize(row.value()).ok())
        .collect()
}

pub fn read(state: &ThreadState) -> Option<Session> {
    let projection = state.projection.as_ref()?;
    let folder = |key: &str| projection.thread.str(key).map(str::to_owned);
    Some(Session {
        view: View {
            runs: decoded(&projection.runs),
            messages: decoded(&projection.messages),
            turn_items: decoded(&projection.turn_items),
        },
        worktree_path: folder("worktreePath"),
        branch: folder("branch"),
    })
}

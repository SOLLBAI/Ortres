//! What teams leave on the server: the sessions their members left for new ones
//! (`useRetiredTeamSessions.ts`) and the worktrees of teams that are gone
//! (`teamDeletionWorktrees.ts`).

use std::collections::VecDeque;

use ortres_shared::team_runtime::deletion::PurgedMember;
use ortres_shared::team_runtime::sessions::{
    drop_past_session, expired_past_sessions, mark_past_session_archived, past_sessions_to_archive,
    same_path,
};
use ortres_shared::team_runtime::state::{iso, millis};

use super::*;
use crate::live::commands::DISPATCH_COMMAND;
use crate::shell::sidebar::model::can_archive;

/// A session that no member names is swept only once this old, so that the new one of another app
/// is safe.
const ORPHAN_GRACE_MS: i64 = 30 * 60 * 1000;
/// The waits for a worktree that an editor or a process still holds.
const RELEASE_RETRIES: [Duration; 3] = [
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
];

pub(super) struct Worktree {
    member: PurgedMember,
    path: String,
}

/// A session that a request names but no member has any more.
#[derive(Debug, PartialEq)]
pub(super) struct Adopted {
    pub agent_id: String,
    pub thread_id: String,
    pub task: String,
    pub ended_at: String,
}

/// `orphanTeamSessions`: which left sessions join a member's earlier ones, and which are archived
/// as they are.
pub(super) fn orphans(state: &State, sessions: &[&Row], now: i64) -> (Vec<Adopted>, Vec<String>) {
    let mut named: HashSet<&str> = HashSet::new();
    for agent in &state.agents {
        named.extend(agent.thread_id.as_deref());
        named.extend(
            agent
                .past_sessions
                .iter()
                .map(|past| past.thread_id.as_str()),
        );
    }
    let running = state.group_requests.iter().filter(|it| it.is_running());
    named.extend(running.filter_map(|request| request.thread_id.as_deref()));
    let (mut adopted, mut archived) = (Vec::new(), Vec::new());
    for row in sessions {
        let created_at = row.str("createdAt").unwrap_or_default();
        let is_old = millis(created_at).is_some_and(|at| now - at >= ORPHAN_GRACE_MS);
        if named.contains(row.id())
            || row.str("archivedAt").is_some()
            || !can_archive(row)
            || !is_old
        {
            continue;
        }
        let owner = state.group_requests.iter().rfind(|request| {
            request.thread_id.as_deref() == Some(row.id())
                && state.agent(&request.agent_id).is_some()
        });
        match owner {
            None => archived.push(row.id().to_owned()),
            Some(request) => adopted.push(Adopted {
                agent_id: request.agent_id.clone(),
                thread_id: row.id().to_owned(),
                task: request.text.clone(),
                ended_at: created_at.to_owned(),
            }),
        }
    }
    (adopted, archived)
}

impl Teams {
    /// Archives and deletes left sessions of a project. It runs when its document or a thread
    /// changed; a command that failed is not sent again.
    pub(super) fn sweep_sessions(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let Some(rows) = self.rows.clone() else {
            return;
        };
        if !self.connected || !holds(cx, OPERATE) {
            return;
        }
        let Some(project) = self.projects.get_mut(project_id) else {
            return;
        };
        if !project.runtime.is_ready() {
            return;
        }
        let sessions: Vec<&Row> = rows
            .iter()
            .filter(|row| {
                row.str("projectId") == Some(project_id)
                    && !flag(row.value(), "deleted")
                    && list(row.value(), "tags")
                        .iter()
                        .any(|tag| tag == calls::SESSION_TAG)
            })
            .collect();
        let held = |id: &str| sessions.iter().find(|row| row.id() == id);
        let is_archived = |id: &str| held(id).is_some_and(|row| row.str("archivedAt").is_some());
        let now = now_ms();
        let (adopted, orphaned, left, expired) = project.runtime.read(|state| {
            let (adopted, orphaned) = orphans(state, &sessions, now);
            let left = past_sessions_to_archive(state, |id| {
                is_archived(id) || held(id).is_none_or(|row| can_archive(row))
            });
            let expired = expired_past_sessions(state, now);
            (adopted, orphaned, left, expired)
        });
        let (archived, left): (Vec<String>, Vec<String>) =
            left.into_iter().partition(|id| is_archived(id));
        let handled = &mut project.handled;
        let mut commands = Vec::new();
        for (kind, ids, records) in [
            ("thread.archive", orphaned, false),
            ("thread.archive", left, true),
            ("thread.delete", expired, true),
        ] {
            for id in ids {
                if handled.insert(id.clone()) {
                    commands.push((kind, id, records));
                }
            }
        }
        for (kind, thread_id, records) in commands {
            let command = json!({ "type": kind, "commandId": new_id(), "threadId": thread_id });
            let project_id = project_id.to_owned();
            live::call(
                cx,
                DISPATCH_COMMAND,
                command,
                move |this: &mut Self, answer, cx| {
                    if !records {
                        return;
                    }
                    // A thread this app no longer holds is archived or gone; either way it is done.
                    let rows = this.rows.iter().flat_map(|rows| rows.iter());
                    if answer.is_err() && rows.into_iter().any(|row| row.id() == thread_id) {
                        return;
                    }
                    if let Some(project) = this.projects.get_mut(&project_id) {
                        project.handled.remove(&thread_id);
                    }
                    this.run(&project_id, cx, |runtime, now| {
                        runtime.edit(now, |state| {
                            if kind == "thread.delete" {
                                drop_past_session(state, &thread_id);
                            } else {
                                mark_past_session_archived(state, &thread_id, &iso(now));
                            }
                        });
                    });
                },
            );
        }
        if !adopted.is_empty() || !archived.is_empty() {
            self.run(project_id, cx, |runtime, now| {
                runtime.edit(now, |state| {
                    for session in &adopted {
                        if let Some(agent) = state.agent_mut(&session.agent_id) {
                            let thread_id = Some(session.thread_id.as_str());
                            agent.retire_session(thread_id, &session.task, &session.ended_at);
                        }
                    }
                    for id in &archived {
                        mark_past_session_archived(state, id, &iso(now));
                    }
                });
            });
        }
    }

    /// Removes the worktrees of members whose team is gone, once their threads are known. The
    /// branches stay.
    pub(super) fn clear_worktrees(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let (Some(rows), Some(project)) = (&self.rows, self.projects.get_mut(project_id)) else {
            return;
        };
        let mut worktrees = VecDeque::new();
        project.cleared.retain(|member| {
            let Some(row) = rows.iter().find(|row| row.id() == member.thread_id) else {
                return true;
            };
            let path = row.str("worktreePath").unwrap_or_default().trim();
            if !path.is_empty() && !same_path(path, &project.root) {
                worktrees.push_back(Worktree {
                    member: member.clone(),
                    path: path.to_owned(),
                });
            }
            false
        });
        self.remove_next(project_id.to_owned(), worktrees, 0, cx);
    }

    fn remove_next(
        &mut self,
        project_id: String,
        mut worktrees: VecDeque<Worktree>,
        tries: usize,
        cx: &mut Context<Self>,
    ) {
        let (Some(worktree), Some(project)) = (worktrees.front(), self.projects.get(&project_id))
        else {
            return;
        };
        let request = json!({ "cwd": project.root, "path": worktree.path, "force": false });
        live::call(
            cx,
            "vcs.removeWorktree",
            request,
            move |this: &mut Self, answer, cx| {
                if answer.is_err()
                    && let Some(wait) = RELEASE_RETRIES.get(tries)
                {
                    let wait = *wait;
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(wait).await;
                        let _ = this.update(cx, |this, cx| {
                            this.remove_next(project_id, worktrees, tries + 1, cx);
                        });
                    })
                    .detach();
                    return;
                }
                let Some(worktree) = worktrees.pop_front() else {
                    return;
                };
                if answer.is_ok() {
                    let command = json!({
                        "type": "thread.metadata.update",
                        "commandId": new_id(),
                        "threadId": worktree.member.thread_id,
                        "worktreePath": null,
                        "branch": null,
                    });
                    live::call(cx, DISPATCH_COMMAND, command, |_: &mut Self, _, _| {});
                } else {
                    cx.emit(TeamEvent::WorktreeKept {
                        project_id: project_id.clone(),
                        agent_name: worktree.member.agent_name,
                    });
                }
                this.remove_next(project_id, worktrees, 0, cx);
            },
        );
    }
}

//! Starting a member's turn: the lease, the session and its worktree, and the text it gets.

use serde_json::Value;

use super::super::inbox::{chain_above, free_members, stopped_work_taken_by, takeover_turn_text};
use super::super::prompts::{
    NewWorktree, TeamTurn, handoff_turn_text, next_steps, provider_switch_summary, replies_block,
    standalone_turn_text, team_turn_text, turn_heading,
};
use super::super::recovery::{
    COMPACT_COMMAND, COMPACTED, RecoveryStep, Resume, RunFailure, continue_turn_text,
    resume_request,
};
use super::super::requests::{
    DeferredTurn, Handoff, Prepared, StartRequest, fail_unstarted_task, forget_session,
    mark_dispatched, may_retry, prepared, resumable_task, start_request, stopped_task_ids,
};
use super::super::sessions::{member_task_settled, needs_own_worktree, same_path};
use super::super::settle::{Settle, settle_request};
use super::super::state::{Agent, Group, KeptWorktree, Request, State, Worktree, some};
use super::super::words::msg;
use super::settling::End;
use super::{Call, CallError, NewThread, Place, Runtime, StartTurn};
use crate::branch_names::build_temporary_worktree_branch_name;
use crate::js_text::js_trim;

/// One request to one member (`sendGroupRequest`).
#[derive(Clone, Debug, Default)]
pub(super) struct Outgoing {
    pub group_id: String,
    pub agent_id: String,
    pub text: String,
    pub handoff: Option<Handoff>,
    pub depth: Option<u64>,
    pub answers_manager: bool,
    /// Keeps the opening message in the session (results routed back to an agent).
    pub hidden: bool,
    /// Waiting messages this request sends together; the last one's id is the request's.
    pub batched_message_ids: Vec<String>,
    pub continues_task_id: Option<String>,
    pub takeover: bool,
    pub status_wake: bool,
    pub supersedes_task_id: Option<String>,
    /// A failed request to run again with the same words and task.
    pub retries_request_id: Option<String>,
    pub reports_task_ids: Vec<String>,
    /// The message with the question of the agent that the user answers.
    pub answers_message_id: Option<String>,
    /// A fixed id, for a turn that may start only once whichever client asks.
    pub request_id: Option<String>,
    /// Reads the replies waiting for the agent.
    pub reads_inbox: bool,
}

/// One turn on its way to a session (`deliverGroupTurn`).
struct Delivery {
    request_id: String,
    agent: Agent,
    /// `None` for a lone agent's own chat.
    group: Option<Group>,
    thread_id: String,
    first_turn: bool,
    turn_message_id: String,
    text: String,
    heading: Option<String>,
    /// Replies that came in since the agent's last turn.
    replies: String,
    /// Sent exactly as written (a `/compact` command).
    raw: bool,
    /// A new session that carries on in the old session's worktree.
    worktree: Option<Worktree>,
    carryover: Option<String>,
    reintroduce: bool,
}

/// What a kept worktree is good for.
enum Kept {
    Branch(NewWorktree),
    /// It holds uncommitted work and stays as it is.
    Dirty,
    Unusable,
}

/// How a run ended that is told to go on.
pub(super) struct Stopped {
    pub status: String,
    pub text: String,
    pub failure: Option<RunFailure>,
    pub worktree: Option<Worktree>,
    pub by_user: bool,
    pub process_lost: bool,
}

/// Where the turn runs.
#[derive(Default)]
struct Folder {
    own_worktree: bool,
    carried: Option<Worktree>,
    new_worktree: Option<NewWorktree>,
    moved_to_shared: bool,
}

impl Runtime {
    pub(super) async fn claim(&self, request_id: &str) -> bool {
        self.try_claim(request_id).await.unwrap_or(false)
    }

    /// Whether this client has the request now, or why the server could not say.
    pub(super) async fn try_claim(&self, request_id: &str) -> Result<bool, CallError> {
        let answer = self
            .call(Call::Claim {
                request_id: request_id.into(),
            })
            .await;
        let claimed = answer.map(|answer| answer["claimed"] == true);
        let mut inner = self.0.borrow_mut();
        if matches!(claimed, Ok(true)) {
            inner.mine.insert(request_id.into());
        } else {
            inner.mine.remove(request_id);
        }
        claimed
    }

    pub(super) fn send(&self, outgoing: Outgoing) {
        let runtime = self.clone();
        self.spawn(async move {
            runtime.start(outgoing).await;
        });
    }

    /// `sendGroupRequest`: `false` when another client runs it already, or the member is gone.
    pub(super) async fn start(&self, input: Outgoing) -> bool {
        let request_id = input
            .request_id
            .clone()
            .or_else(|| input.batched_message_ids.last().cloned())
            .unwrap_or_else(|| self.new_id());
        {
            let mut inner = self.0.borrow_mut();
            inner.starting.insert(input.agent_id.clone());
            if input.reads_inbox {
                inner.reading.insert(input.agent_id.clone());
            }
        }
        // One client runs each request. Claimed before the document is read, since it changes
        // meanwhile. Tried twice: one failed call must not drop a task.
        let claimed = self.claim(&request_id).await || self.claim(&request_id).await;
        self.0.borrow_mut().starting.remove(&input.agent_id);
        if input.reads_inbox {
            self.0.borrow_mut().reading.remove(&input.agent_id);
        }
        if !claimed {
            return false;
        }
        let input = self.read_again(input);
        let Some(delivery) = self.begin(input, request_id) else {
            return false;
        };
        self.deliver(delivery).await;
        true
    }

    /// Writes the request into the document and makes the turn its session gets.
    fn begin(&self, input: Outgoing, request_id: String) -> Option<Delivery> {
        let retried = match &input.retries_request_id {
            None => None,
            Some(id) => Some(self.read(|state| {
                state
                    .request(id)
                    .filter(|request| {
                        request.agent_id == input.agent_id
                            && request.group_id == input.group_id
                            && may_retry(state, request)
                    })
                    .cloned()
            })?),
        };
        let agent = self.read(|state| state.agent(&input.agent_id).cloned())?;
        let group = self.group(&input.group_id);
        let standalone = agent.group_id.is_none() && input.group_id == agent.id;
        if !standalone && group.is_none() {
            return None;
        }
        let automated = input.hidden
            || input.handoff.is_some()
            || input.continues_task_id.is_some()
            || input.supersedes_task_id.is_some()
            || retried.is_some();
        // The user writing to a member whose hand-off failed puts it back on that task.
        let resumes = self.read(|state| {
            let task = resumable_task(state, &input.agent_id, &input.text);
            task.filter(|_| !automated).map(|task| task.id.clone())
        });
        let answers_message_id = input.answers_message_id.or_else(|| {
            self.read(|state| {
                let asked = retried.as_ref()?.message_id.as_str();
                let mut log = state.log(&input.group_id).iter();
                let message = log.find(|message| message.id == asked)?;
                message
                    .reply_to_id
                    .clone()
                    .filter(|_| message.role == "user")
            })
        });
        let resumes_task_id = retried
            .and_then(|request| request.handoff_task_id)
            .or(resumes);
        if let Some(id) = &resumes_task_id {
            // A take-over still held for this task would give the same work to someone else.
            self.0.borrow_mut().deferred.retain(|_, held| {
                held.retain(|turn| turn.supersedes_task_id.as_ref() != Some(id));
                !held.is_empty()
            });
        }
        // A provider switch cannot continue the same session. A member's new task starts a new one
        // when the team wants that, so its context does not pile up across tasks.
        let switched = agent.changed_provider();
        let new_task = input.handoff.is_some()
            && agent.thread_id.is_some()
            && group
                .as_ref()
                .is_some_and(|group| !group.leads(&agent.id) && group.new_session_per_task());
        let new_session = switched || new_task;
        let kept_thread = agent.thread_id.clone().filter(|_| !new_session);
        let first_turn = kept_thread.is_none();
        let thread_id = kept_thread.unwrap_or_else(|| self.new_id());
        let turn_message_id = self.new_id();
        let carryover = switched.then(|| {
            self.read(|state| provider_switch_summary(&agent, state.log(&input.group_id)))
        });
        let request = StartRequest {
            group_id: input.group_id,
            agent_id: input.agent_id,
            text: input.text.clone(),
            request_id: request_id.clone(),
            thread_id: thread_id.clone(),
            new_session,
            turn_message_id: turn_message_id.clone(),
            handoff: input.handoff.clone(),
            batched_message_ids: input.batched_message_ids,
            depth: input.depth,
            answers_manager: input.answers_manager,
            hidden: input.hidden,
            continues_task_id: input.continues_task_id,
            takeover: input.takeover,
            status_wake: input.status_wake,
            supersedes_task_id: input.supersedes_task_id,
            resumes_task_id,
            reports_task_ids: input.reports_task_ids,
            answers_message_id: answers_message_id.clone(),
        };
        if !self.change_if(|state, stamp| start_request(state, request, stamp)) {
            return None;
        }
        let (text, heading, fresh) = self.read(|state| {
            let message_id = state
                .request(&request_id)
                .map(|request| request.message_id.as_str())
                .unwrap_or_default();
            let from = input
                .handoff
                .as_ref()
                .and_then(|handoff| Some((state.agent(&handoff.from_agent_id)?, handoff)));
            let asked = answers_message_id.as_ref().and_then(|id| {
                let mut log = state.log(&group.as_ref()?.id).iter();
                log.find(|message| message.id == *id)?.ask.as_ref()
            });
            let text = from.map_or_else(
                || match asked {
                    Some(ask) => format!(
                        "[The user answers your question \"{}\"]\n{}",
                        ask.question, input.text
                    ),
                    None => input.text.clone(),
                },
                |(from, handoff)| {
                    let above = chain_above(state, Some(&handoff.task_id));
                    let mut except: Vec<&str> =
                        above.iter().map(|member| member.id.as_str()).collect();
                    except.push(&from.id);
                    let further: Vec<&Agent> = above
                        .iter()
                        .copied()
                        .filter(|member| member.id != from.id)
                        .collect();
                    handoff_turn_text(
                        from,
                        group
                            .as_ref()
                            .is_some_and(|group| group.is_manager(&from.id)),
                        &input.text,
                        &further,
                        message_id,
                        &next_steps(state, &agent.id, &except),
                        group
                            .as_ref()
                            .and_then(|group| state.agent(group.deputy_id.as_deref()?))
                            .filter(|manager| manager.id != agent.id)
                            .map(|manager| manager.name.as_str()),
                    )
                },
            );
            let heading = turn_heading(
                from.map(|(from, _)| from.name.as_str()),
                input.hidden,
                Some(message_id).filter(|id| !input.hidden && !id.is_empty()),
            );
            (text, heading, state.agent(&agent.id).cloned())
        });
        let replies = replies_block(&agent.pending_replies);
        Some(Delivery {
            request_id,
            agent: fresh.filter(|_| new_session).unwrap_or(agent),
            group,
            thread_id,
            first_turn,
            turn_message_id,
            text,
            heading,
            replies,
            raw: false,
            worktree: None,
            carryover,
            reintroduce: false,
        })
    }

    /// Ends a request whose session refused to start.
    fn refuse(&self, request_id: &str, reason: String) {
        self.settle(
            request_id,
            End {
                text: reason,
                ..End::default()
            },
        );
    }

    async fn deliver(&self, turn: Delivery) {
        let id = turn.request_id.clone();
        self.0.borrow_mut().delivering.insert(id.clone());
        if let Err(reason) = self.try_deliver(turn).await {
            self.0.borrow_mut().delivering.remove(&id);
            self.refuse(&id, reason);
        }
        self.0.borrow_mut().delivering.remove(&id);
    }

    async fn try_deliver(&self, mut turn: Delivery) -> Result<(), String> {
        let name = turn.agent.name.clone();
        let model = js_trim(&turn.agent.model).to_owned();
        if js_trim(&turn.agent.provider_instance_id).is_empty() || model.is_empty() {
            return Err(format!(
                "{name} has no harness or model selected, so it could not run this request."
            ));
        }
        let folder = self.settle_folder(&turn).await?;
        if turn.group.is_none() && turn.agent.profile_id.is_none() && !turn.raw {
            self.give_profile(&mut turn.agent).await;
        }
        let (text, key) = self.turn_text(&turn, &folder);
        // Stop can arrive while the turn's worktree is made, before there is any run to interrupt.
        match self.read(|state| prepared(state, &turn.request_id)) {
            Prepared::Start => {}
            stopped => {
                if stopped == Prepared::Stop {
                    let text = msg("Stopped before it started.", &[]);
                    self.change(|state, stamp| {
                        let end = Settle {
                            request_id: &turn.request_id,
                            text: &text,
                            status: Some("interrupted"),
                            ..Settle::default()
                        };
                        settle_request(state, &end, stamp)
                    });
                }
                if turn.first_turn {
                    self.forget(&turn);
                }
                return Ok(());
            }
        }
        self.change(|state, stamp| mark_dispatched(state, &turn.request_id, stamp.at));
        if turn.first_turn && turn.group.is_some() {
            // The server gives a session its team tools only once the saved team names its thread.
            self.save_now().await;
        }
        let creates = turn.first_turn.then(|| NewThread {
            title: match &turn.group {
                Some(group) => format!("{} · {name}", group.name),
                None => name.clone(),
            },
            profile_id: turn.agent.profile_id.clone(),
            place: match &folder.carried {
                Some(kept) => Place::Worktree {
                    path: kept.path.clone(),
                    branch: kept.branch.clone(),
                },
                None if folder.own_worktree => Place::NewWorktree,
                None => Place::ProjectFolder,
            },
        });
        let start = StartTurn {
            thread_id: turn.thread_id.clone(),
            message_id: turn.turn_message_id.clone(),
            text,
            instance_id: turn.agent.provider_instance_id.clone(),
            effort: self.effort(&turn.agent),
            model,
            execution_mode: execution_mode(&turn.agent, turn.group.as_ref()).to_owned(),
            creates,
        };
        match self.call(Call::StartTurn(Box::new(start))).await {
            Ok(_) => {
                if turn.first_turn {
                    self.send_off(Call::TagSession {
                        thread_id: turn.thread_id.clone(),
                    });
                }
                if let Some(key) = key {
                    // The session now knows this team; later turns resend it when it changes.
                    self.change_agent(&turn.agent.id, |agent| {
                        agent.session_roster_key = Some(key);
                    });
                }
                Ok(())
            }
            Err(CallError { message, .. }) => {
                if turn.first_turn {
                    self.forget(&turn);
                }
                Err(format!("Could not start {name}'s session: {message}"))
            }
        }
    }

    /// Its session was never created: the next request makes a new one.
    fn forget(&self, turn: &Delivery) {
        self.change(|state, _| forget_session(state, &turn.agent.id, &turn.thread_id));
    }

    pub(super) fn change_agent(&self, id: &str, change: impl FnOnce(&mut Agent)) {
        self.change_if(|state, _| state.agent_mut(id).map(change).is_some());
    }

    fn effort(&self, agent: &Agent) -> Option<(String, String)> {
        let effort = js_trim(some(&agent.effort)?);
        let inner = self.0.borrow();
        let key = (agent.provider_instance_id.clone(), agent.model.clone());
        let (option, values) = inner.facts.efforts.get(&key)?;
        values
            .iter()
            .any(|value| value == effort)
            .then(|| (option.clone(), effort.to_owned()))
    }

    async fn give_profile(&self, agent: &mut Agent) {
        let Ok(value) = serde_json::to_value(&*agent) else {
            return;
        };
        let answer = self.call(Call::CreateProfile { agent: value }).await;
        let Some(id) = answer
            .ok()
            .and_then(|answer| answer["profile"]["id"].as_str().map(str::to_owned))
        else {
            return;
        };
        agent.profile_id = Some(id.clone());
        self.change_agent(&agent.id, |agent| agent.profile_id = Some(id));
    }

    /// A member keeps one worktree across tasks, and changes folder only between them.
    async fn settle_folder(&self, turn: &Delivery) -> Result<Folder, String> {
        let mut folder = Folder {
            carried: turn.worktree.clone(),
            ..Folder::default()
        };
        let (is_git, root) = {
            let inner = self.0.borrow();
            (inner.git, inner.root.clone())
        };
        let Some(group) = turn.group.as_ref().filter(|_| is_git) else {
            return Ok(folder);
        };
        let id = &turn.agent.id;
        let (own, now, settled) = self.read(|state| {
            let task = state
                .request(&turn.request_id)
                .and_then(|request| state.handoff_of(request));
            (
                needs_own_worktree(group, id, task),
                state.agent(id).unwrap_or(&turn.agent).clone(),
                member_task_settled(state, id),
            )
        });
        folder.own_worktree = own;
        let kept = now.kept_worktree.clone();
        let places = !turn.first_turn
            && turn.worktree.is_none()
            && !group.leads(id)
            && kept.as_ref().map_or(settled, |kept| kept.finished);
        // While the thread list loads, the worktree it keeps is where its session runs.
        let known = self.0.borrow().facts.folders.get(&turn.thread_id).cloned();
        let session_path = known.unwrap_or_else(|| kept.map(|kept| kept.path));
        let in_project = session_path
            .as_deref()
            .is_none_or(|path| same_path(path, &root));
        let reuse = now
            .worktree_to_reuse(turn.first_turn)
            .filter(|_| own && turn.worktree.is_none());
        let reused = match reuse {
            Some(path) => Some(self.branch_in_kept(id, path, &root).await),
            None => None,
        };
        let is_none = matches!(reused, None | Some(Kept::Unusable));
        match reused {
            Some(Kept::Branch(branch)) if turn.first_turn => {
                folder.carried.get_or_insert(Worktree {
                    path: branch.path,
                    branch: Some(branch.branch),
                });
            }
            Some(Kept::Branch(branch)) => {
                let _ = self
                    .move_session(&turn.thread_id, Some((&branch.path, &branch.branch)))
                    .await;
                folder.new_worktree = Some(NewWorktree {
                    from_shared_folder: in_project,
                    ..branch
                });
            }
            // Its uncommitted work stays there; the new session gets a worktree of its own.
            Some(Kept::Dirty) if turn.first_turn => self.keep_worktree(id, None),
            _ => {}
        }
        let removed =
            self.read(|state| state.agent(id).is_some_and(|agent| agent.worktree_removed));
        if turn.first_turn {
            if removed {
                self.change_agent(id, |agent| agent.worktree_removed = false);
            }
            return Ok(folder);
        }
        let from_shared = places && own && is_none && in_project;
        if own && (removed || from_shared) {
            let Some(made) = self.new_worktree(&turn.thread_id).await else {
                return Err(format!(
                    "{} needs a fresh git worktree for this request, but it could not be made.",
                    turn.agent.name
                ));
            };
            folder.new_worktree = Some(NewWorktree {
                from_shared_folder: from_shared,
                ..made
            });
            self.change_agent(id, |agent| agent.worktree_removed = false);
        }
        // A task that needs no worktree stays in the one the member has, but one that is gone would
        // be checked out again when the turn starts: the member moves to the project folder.
        if places
            && !own
            && !in_project
            && let Some(path) = session_path
        {
            let status = self.call(Call::GitStatus { folder: path }).await;
            if status.is_ok_and(|status| status["isRepo"] == false) {
                if self.move_session(&turn.thread_id, None).await.is_err() {
                    return Err(format!(
                        "{}'s worktree is gone, and its session could not move to the project folder.",
                        turn.agent.name
                    ));
                }
                self.keep_worktree(id, None);
                folder.moved_to_shared = true;
            }
        }
        Ok(folder)
    }

    async fn move_session(
        &self,
        thread_id: &str,
        worktree: Option<(&str, &str)>,
    ) -> Result<Value, CallError> {
        self.call(Call::MoveSession {
            thread_id: thread_id.into(),
            worktree: worktree.map(|(path, branch)| (path.into(), branch.into())),
        })
        .await
    }

    async fn new_worktree(&self, thread_id: &str) -> Option<NewWorktree> {
        let branch = build_temporary_worktree_branch_name(&self.new_id());
        let made = self.call(Call::NewWorktree { branch }).await.ok()?;
        let path = made["worktree"]["path"].as_str()?.to_owned();
        let branch = made["worktree"]["refName"].as_str()?.to_owned();
        self.move_session(thread_id, Some((&path, &branch)))
            .await
            .ok()?;
        Some(NewWorktree {
            path,
            branch,
            previous_branch: None,
            from_shared_folder: false,
        })
    }

    /// `withKeptWorktree`
    pub(super) fn keep_worktree(&self, agent_id: &str, kept: Option<KeptWorktree>) {
        self.change_agent(agent_id, |agent| {
            agent.kept_worktree = kept;
            agent.worktree_removed = false;
        });
    }

    /// `startBranchInKeptWorktree`: a new branch, from what the project folder has checked out, in
    /// the worktree a member kept.
    async fn branch_in_kept(&self, agent_id: &str, path: &str, root: &str) -> Kept {
        let status = |folder: &str| {
            self.call(Call::GitStatus {
                folder: folder.into(),
            })
        };
        let kept = status(path).await;
        if kept.as_ref().is_ok_and(|kept| kept["isRepo"] == false) {
            self.change_agent(agent_id, |agent| {
                agent.kept_worktree = None;
                agent.worktree_removed = true;
            });
            return Kept::Unusable;
        }
        let Ok(kept) = kept else {
            self.keep_worktree(agent_id, None);
            return Kept::Unusable;
        };
        if kept["hasWorkingTreeChanges"] == true {
            return Kept::Dirty;
        }
        let project = status(root).await.unwrap_or_default();
        let start = project["refName"]
            .as_str()
            .or_else(|| project["headCommit"].as_str());
        let name = build_temporary_worktree_branch_name(&self.new_id());
        let made = match start {
            Some(start) => {
                let call = Call::NewBranch {
                    folder: path.into(),
                    name: name.clone(),
                    start: start.into(),
                };
                self.call(call).await.is_ok()
            }
            None => false,
        };
        if !made {
            self.keep_worktree(agent_id, None);
            return Kept::Unusable;
        }
        let reused = KeptWorktree {
            path: path.into(),
            finished: false,
        };
        self.keep_worktree(agent_id, Some(reused));
        Kept::Branch(NewWorktree {
            path: path.into(),
            branch: name,
            previous_branch: kept["refName"].as_str().map(str::to_owned),
            from_shared_folder: false,
        })
    }

    /// The text of the turn, and what the session knows of its team after it.
    fn turn_text(&self, turn: &Delivery, folder: &Folder) -> (String, Option<String>) {
        if turn.raw {
            return (turn.text.clone(), None);
        }
        let inner = self.0.borrow();
        let Some(group) = &turn.group else {
            return standalone_turn_text(
                &turn.agent,
                turn.heading.as_deref(),
                &turn.text,
                turn.first_turn,
                turn.carryover.as_deref(),
                &turn.replies,
            );
        };
        let in_worktree = turn.first_turn && (folder.own_worktree || folder.carried.is_some());
        let (text, key) = team_turn_text(
            &inner.state,
            &TeamTurn {
                agent: &turn.agent,
                group,
                stopped_task_ids: stopped_task_ids(&inner.state),
                text: &turn.text,
                first_turn: turn.first_turn,
                heading: turn.heading.as_deref(),
                in_worktree: in_worktree || folder.carried.is_some(),
                in_shared_folder: turn.first_turn
                    && !group.leads(&turn.agent.id)
                    && inner.git
                    && !in_worktree,
                git_project: inner.git,
                new_worktree: folder.new_worktree.clone(),
                moved_to_shared_folder: folder.moved_to_shared.then_some(inner.root.as_str()),
                carryover: turn.carryover.as_deref(),
                reintroduce: turn.reintroduce,
                replies: &turn.replies,
            },
        );
        (text, Some(key))
    }

    /// `sendHandoff`: a task whose session never starts ends as failed instead of waiting.
    pub(super) fn send_handoff(&self, outgoing: Outgoing) {
        let Some(task_id) = outgoing.handoff.as_ref().map(|it| it.task_id.clone()) else {
            return;
        };
        // Taken back before it was sent: its card waits in To do again.
        if self.read(|state| state.task(&task_id).is_some_and(|task| task.returned)) {
            return;
        }
        let runtime = self.clone();
        self.spawn(async move {
            let lost = Request {
                group_id: outgoing.group_id.clone(),
                agent_id: outgoing.agent_id.clone(),
                text: outgoing.text.clone(),
                handoff_task_id: Some(task_id.clone()),
                depth: outgoing.depth,
                ..Request::default()
            };
            if runtime.start(outgoing).await
                || !runtime.change_if(|state, stamp| fail_unstarted_task(state, &task_id, stamp))
            {
                return;
            }
            let happened = "did not get its task: its session could not start";
            runtime.pass_on(&lost, "", None, Some(happened));
            runtime.wake_idle_manager(&lost.group_id, false);
        });
    }

    /// `passOnStoppedWork`: hands work that ended before it was finished, with what was done so
    /// far, to whoever asked for it, or the manager, to pass on.
    pub(super) fn pass_on(
        &self,
        request: &Request,
        work_so_far: &str,
        failure: Option<&RunFailure>,
        happened: Option<&str>,
    ) {
        let takeover = self.read(|state| {
            let group = state.group(&request.group_id)?;
            let taker = stopped_work_taken_by(state, group, request)?;
            let stopped = state.agent(&request.agent_id);
            let task = state.handoff_of(request);
            let name = stopped.map_or("", |agent| agent.name.as_str());
            let busy = taker.paused_by_user || state.is_busy(&taker.id);
            // Finishing the taker's task marks the one that stopped as done.
            let failed = task.or_else(|| {
                state
                    .tasks
                    .iter()
                    .rfind(|task| task.agent_id == request.agent_id && task.status == "failed")
            });
            let turn = DeferredTurn {
                group_id: group.id.clone(),
                agent_id: taker.id.clone(),
                text: takeover_turn_text(
                    name,
                    task.map_or(request.text.as_str(), |task| &task.title),
                    work_so_far,
                    &free_members(state, &group.id, &[&taker.id, &request.agent_id]),
                    failure,
                    happened,
                ),
                supersedes_task_id: failed.map(|task| task.id.clone()),
                // The asker's own place in the chain, so the next hand-off is as deep as this one.
                depth: request.depth.unwrap_or(0).saturating_sub(1),
            };
            Some((turn, busy))
        });
        let Some((turn, busy)) = takeover else {
            return;
        };
        // A busy taker reads it when its run ends, a paused one on Resume.
        if busy {
            self.defer(turn);
            return;
        }
        let group_id = turn.group_id.clone();
        self.follow_up(&group_id, |this| {
            let runtime = this.clone();
            this.spawn(async move {
                if !runtime.start(takeover_turn(turn.clone())).await {
                    let group_id = turn.group_id.clone();
                    runtime.defer(turn);
                    runtime.wake_idle_manager(&group_id, false);
                }
            });
        });
    }

    fn defer(&self, turn: DeferredTurn) {
        let key = (turn.group_id.clone(), turn.agent_id.clone());
        let mut inner = self.0.borrow_mut();
        inner.deferred.entry(key).or_default().push(turn);
    }

    /// `resumeGroupRequest`: gets a member that stopped mid-run going again, in its own session, a
    /// new one or on a backup model. The request keeps running under a new turn.
    pub(super) fn resume(&self, request_id: &str, step: RecoveryStep, stopped: Stopped) {
        let turn_message_id = self.new_id();
        let new_thread = match &step {
            RecoveryStep::Switch { new_session, .. } => *new_session,
            step => *step == RecoveryStep::Fresh,
        }
        .then(|| self.new_id());
        let resumed = self.apply(|state, stamp| {
            let input = Resume {
                request_id,
                step: &step,
                status: &stopped.status,
                turn_message_id: &turn_message_id,
                thread_id: new_thread.as_deref(),
                failure: stopped.failure.as_ref(),
                work_so_far: &stopped.text,
                by_user: stopped.by_user,
                process_lost: stopped.process_lost,
            };
            resume_request(state, &input, stamp)
        });
        let Some(new_session) = resumed else {
            return;
        };
        self.changed();
        let runtime = self.clone();
        let request_id = request_id.to_owned();
        self.spawn(async move {
            if let RecoveryStep::Continue {
                wait_ms: Some(wait_ms),
            } = step
            {
                // The new turn is not on the server yet; without this it reads as lost.
                runtime.0.borrow_mut().delivering.insert(request_id.clone());
                let _ = runtime.sleep(&continue_key(&request_id), wait_ms).await;
                runtime.0.borrow_mut().delivering.remove(&request_id);
            }
            let compacts = step == RecoveryStep::Compact;
            let delivery = runtime.read(|state| {
                // The user may have stopped it, or another turn taken over, while it waited.
                let request = state.request(&request_id).filter(|request| {
                    request.is_running()
                        && !request.stop_requested
                        && request.turn_message_id.as_ref() == Some(&turn_message_id)
                })?;
                resumed_delivery(state, request, new_session, compacts, &stopped)
            });
            if let Some(delivery) = delivery {
                runtime.deliver(delivery).await;
            }
        });
    }
}

/// The timer of a member that waits for its provider before it goes on.
pub(super) fn continue_key(request_id: &str) -> String {
    format!("continue {request_id}")
}

fn resumed_delivery(
    state: &State,
    request: &Request,
    new_session: bool,
    compacts: bool,
    stopped: &Stopped,
) -> Option<Delivery> {
    let text = if compacts {
        COMPACT_COMMAND.into()
    } else {
        continue_turn_text(&stopped.status, &request.text, &stopped.text, new_session)
    };
    Some(Delivery {
        request_id: request.id.clone(),
        agent: state.agent(&request.agent_id)?.clone(),
        group: state.group(&request.group_id).cloned(),
        thread_id: request.thread_id.clone()?,
        first_turn: new_session,
        turn_message_id: request.turn_message_id.clone()?,
        text,
        heading: turn_heading(None, true, None).filter(|_| !compacts),
        replies: String::new(),
        raw: compacts,
        worktree: stopped.worktree.clone().filter(|_| new_session),
        carryover: None,
        reintroduce: !compacts && !new_session && stopped.status == COMPACTED,
    })
}

pub(super) fn takeover_turn(turn: DeferredTurn) -> Outgoing {
    Outgoing {
        group_id: turn.group_id,
        agent_id: turn.agent_id,
        text: turn.text,
        depth: Some(turn.depth),
        supersedes_task_id: turn.supersedes_task_id,
        hidden: true,
        takeover: true,
        ..Outgoing::default()
    }
}

/// `resolveExecutionMode`: a member that follows the team takes the team's level.
fn execution_mode<'a>(agent: &'a Agent, group: Option<&'a Group>) -> &'a str {
    group
        .filter(|_| agent.follows_team_access)
        .and_then(|group| some(&group.default_execution_mode))
        .unwrap_or(&agent.execution_mode)
}

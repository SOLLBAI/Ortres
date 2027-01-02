//! Runs the teams of one project (`useAgentsWorkspace.ts`, `GroupSessionWatchers.tsx`).
//!
//! It holds the project's document and does nothing by itself: the host tells it the time, what
//! the sessions say and what the server answered, and carries out the [`Effect`]s it asks for.
//! Work that waits for an answer is written as a future, which [`Runtime`] polls itself.

mod actions;
mod delivery;
mod exec;
mod saving;
mod settling;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
mod waking;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde_json::Value;

use self::exec::{Slot, Task};
use super::deletion::PurgedMember;
use super::requests::DeferredTurn;
use super::saving::{LogMarks, retain, work_out_ids};
use super::simulated::{self, has_simulated_work};
use super::stamp::Stamp;
use super::state::{Group, State, empty, iso};
use super::sync::Base;
use super::taking_back::{arrive_returned_cards, return_left_cards};
use super::task_cards::number_cards;
use super::turn::View;
use super::workflow::Harness;

/// How long this client keeps a request to itself, and how often it says so again.
const LEASE_RENEW_MS: i64 = 20_000;
const LEASE_TIMER: &str = "leases";
const SAVE_TIMER: &str = "save";
const SIMULATION_TIMER: &str = "simulation";
const SIMULATION_MS: i64 = 550;

/// The turn a session gets.
#[derive(Clone, Debug, PartialEq)]
pub struct StartTurn {
    pub thread_id: String,
    pub message_id: String,
    pub text: String,
    pub instance_id: String,
    pub model: String,
    /// The reasoning option of the model and its value.
    pub effort: Option<(String, String)>,
    /// `manual`, `supervised` or `autonomous`.
    pub execution_mode: String,
    /// Set for the first turn of a session, which creates its thread.
    pub creates: Option<NewThread>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewThread {
    pub title: String,
    pub profile_id: Option<String>,
    pub place: Place,
}

/// Where a new session works.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    ProjectFolder,
    /// A git worktree of its own, from what the project folder has checked out.
    NewWorktree,
    Worktree {
        path: String,
        branch: Option<String>,
    },
}

/// What the runtime asks of the server. The host picks the method for each.
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    /// The saved document, with the latest messages of each conversation. The answer is the
    /// server's own.
    Load,
    /// Answers with the new `revision`.
    Save {
        state: String,
        revision: Option<Value>,
    },
    /// Answers with `claimed`.
    Claim {
        request_id: String,
    },
    Release {
        request_id: String,
        settled: bool,
    },
    StartTurn(Box<StartTurn>),
    Interrupt {
        thread_id: String,
        reason: Option<&'static str>,
    },
    DeleteThread {
        thread_id: String,
        /// Also what its provider keeps of it.
        with_history: bool,
    },
    StartQueuedRun {
        thread_id: String,
        run_id: String,
    },
    CancelQueuedRun {
        thread_id: String,
        run_id: String,
    },
    /// Marks a thread as a team's session.
    TagSession {
        thread_id: String,
    },
    /// Moves a session to a worktree, or back to the project folder.
    MoveSession {
        thread_id: String,
        worktree: Option<(String, String)>,
    },
    /// Answers with the folder's local git status.
    GitStatus {
        folder: String,
    },
    /// Starts a branch in a worktree that is kept, without the last task's build output.
    NewBranch {
        folder: String,
        name: String,
        start: String,
    },
    /// Answers with `worktree.path` and `worktree.refName`.
    NewWorktree {
        branch: String,
    },
    /// Answers with the `profile` a lone agent's sessions run with.
    CreateProfile {
        agent: Value,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// The answer goes to [`Runtime::answer`] with this id.
    Call(u64, Call),
    /// Something for the user, outside the chat.
    Tell(Notice),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    /// The server refused a workflow change because a team is working; it says why.
    WorkflowUndone(String),
    /// Said once until a save goes through again.
    SaveFailed(String),
    /// An agent or a team finished its work.
    Finished {
        name: String,
        thread_id: Option<String>,
        group_id: Option<String>,
    },
    /// The manager of a team wrote to the user, or asks something.
    ForUser {
        group_id: String,
        team: String,
        text: String,
        asks: bool,
    },
    /// A deleted team is gone for good; the worktrees of these members can go too.
    Cleared(Vec<PurgedMember>),
}

/// A call the server refused or that did not reach it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CallError {
    pub message: String,
    /// The save would change the workflow of a team that is working.
    pub workflow_locked: bool,
}

/// What a session's thread says, as the host last saw it.
#[derive(Clone, Debug, Default)]
pub struct Session {
    pub view: View,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
}

/// What the runtime cannot read from the document.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// Provider instances whose sessions cannot be compacted.
    pub cannot_compact: HashSet<String>,
    /// What a member runs on when a drawn workflow adds it.
    pub harness: Option<Harness>,
    /// The reasoning option of each model, by instance and model, with the values it takes.
    pub efforts: HashMap<(String, String), (String, Vec<String>)>,
    /// The worktree of each agent's session, by thread; `None` for the project folder.
    pub folders: HashMap<String, Option<String>>,
}

struct Timer {
    key: String,
    due: i64,
    run: Box<dyn FnOnce(&Runtime)>,
}

/// Something a held team's settled runs would have started.
type FollowUp = Box<dyn FnOnce(&Runtime)>;

struct Inner {
    state: State,
    root: String,
    now: i64,
    ids: Box<dyn FnMut() -> String>,
    facts: Facts,
    git: bool,
    /// The server's copy was read, so this one may be saved over it.
    ready: bool,
    can_operate: bool,

    effects: Vec<Effect>,
    slots: HashMap<u64, Slot>,
    next_call: u64,
    tasks: Vec<Task>,
    woken: bool,
    timers: Vec<Timer>,

    revision: Option<Value>,
    base: Base,
    confirmed: LogMarks,
    /// Counts the changes of the document; `saved` is the count the server has.
    version: u64,
    saved: u64,
    /// The version that was last looked at for work without a session.
    simulated: Option<u64>,
    first_unsaved: Option<i64>,
    save_failed: bool,
    lane_busy: bool,
    /// A refresh waits for its turn; another one would read the same.
    refresh_waits: bool,
    work_out: HashSet<String>,
    /// Deleted agents whose chats are being deleted now.
    purging: HashSet<String>,
    /// Deleted teams are being cleared now.
    purging_teams: bool,

    sessions: HashMap<String, Rc<Session>>,
    /// How many changes of the board by each session's tools were read from the server.
    board_updates: HashMap<String, usize>,
    /// The requests this client holds the lease of.
    mine: HashSet<String>,
    /// Turns whose end was written here, and turns whose lease is being asked for.
    settled_turns: HashSet<String>,
    settling: HashSet<String>,
    started_queued: HashSet<String>,
    recheck: bool,
    /// Requests whose turn is on its way to the server.
    delivering: HashSet<String>,
    /// Members whose request is being claimed: not running yet, but not free for queued work.
    starting: HashSet<String>,
    /// Members whose inbox turn is being claimed. It reads whatever arrived until it starts.
    reading: HashSet<String>,
    deferred: HashMap<(String, String), Vec<DeferredTurn>>,
    /// Teams the user let work since the app started. All others wait (`teamStartupHold.ts`).
    released: HashSet<String>,
    held_follow_ups: HashMap<String, Vec<FollowUp>>,
    tagging: HashSet<String>,
}

#[derive(Clone)]
pub struct Runtime(Rc<RefCell<Inner>>);

impl Runtime {
    /// `ids` gives a new UUID each time.
    pub fn new(
        project_id: &str,
        root: &str,
        now: i64,
        ids: impl FnMut() -> String + 'static,
    ) -> Self {
        Self(Rc::new(RefCell::new(Inner {
            state: empty(project_id),
            root: root.into(),
            now,
            ids: Box::new(ids),
            facts: Facts::default(),
            git: false,
            ready: false,
            can_operate: true,
            effects: Vec::new(),
            slots: HashMap::new(),
            next_call: 0,
            tasks: Vec::new(),
            woken: false,
            timers: Vec::new(),
            revision: None,
            base: Base::default(),
            confirmed: LogMarks::new(),
            version: 0,
            saved: 0,
            simulated: None,
            first_unsaved: None,
            save_failed: false,
            lane_busy: false,
            refresh_waits: false,
            work_out: HashSet::new(),
            purging: HashSet::new(),
            purging_teams: false,
            sessions: HashMap::new(),
            board_updates: HashMap::new(),
            mine: HashSet::new(),
            settled_turns: HashSet::new(),
            settling: HashSet::new(),
            started_queued: HashSet::new(),
            recheck: false,
            delivering: HashSet::new(),
            starting: HashSet::new(),
            reading: HashSet::new(),
            deferred: HashMap::new(),
            released: HashSet::new(),
            held_follow_ups: HashMap::new(),
            tagging: HashSet::new(),
        })))
    }

    pub fn take_effects(&self) -> Vec<Effect> {
        std::mem::take(&mut self.0.borrow_mut().effects)
    }

    /// The server's answer to a call.
    pub fn answer(&self, id: u64, answer: Result<Value, CallError>, now: i64) {
        self.at(now, |this| {
            let slot = this.0.borrow_mut().slots.remove(&id);
            if let Some(slot) = slot {
                slot.fill(answer);
                this.0.borrow_mut().woken = true;
            }
        });
    }

    /// When [`Runtime::tick`] has something to do.
    pub fn next_due(&self) -> Option<i64> {
        self.0.borrow().timers.iter().map(|timer| timer.due).min()
    }

    pub fn tick(&self, now: i64) {
        self.at(now, Self::run_timers);
    }

    /// Tells what a thread of [`Runtime::watched`] holds now.
    pub fn session(&self, thread_id: &str, session: Session, now: i64) {
        self.at(now, |this| {
            let mut inner = this.0.borrow_mut();
            inner.sessions.insert(thread_id.into(), Rc::new(session));
            inner.recheck = true;
        });
    }

    pub fn set_facts(&self, facts: Facts) {
        self.0.borrow_mut().facts = facts;
    }

    pub fn set_can_operate(&self, can: bool) {
        self.0.borrow_mut().can_operate = can;
    }

    /// Whether the server's document was read.
    pub fn is_ready(&self) -> bool {
        self.0.borrow().ready
    }

    pub fn has_unsaved(&self) -> bool {
        let inner = self.0.borrow();
        inner.version != inner.saved
    }

    /// Rises with every change of the document.
    pub fn version(&self) -> u64 {
        self.0.borrow().version
    }

    pub fn read<R>(&self, read: impl FnOnce(&State) -> R) -> R {
        read(&self.0.borrow().state)
    }

    /// The conversations' sessions the host must follow: those of running requests, and of the
    /// latest request of each agent that ended without a provider error, since the same run can
    /// still answer late.
    pub fn watched(&self) -> HashSet<String> {
        self.read(|state| {
            let latest = state.agents.iter().filter_map(|agent| {
                state
                    .latest_request(&agent.id)
                    .filter(|request| may_answer_late(request))
            });
            state
                .group_requests
                .iter()
                .filter(|request| request.is_running())
                .chain(latest)
                .filter_map(|request| request.thread_id.clone())
                .collect()
        })
    }

    /// Lets work go on until everything waits for the host.
    fn at(&self, now: i64, run: impl FnOnce(&Self)) {
        self.0.borrow_mut().now = now;
        run(self);
        self.pump();
        self.time_simulation();
    }

    /// Moves members without a session on, step by step, as long as a step changes something.
    fn time_simulation(&self) {
        {
            let mut inner = self.0.borrow_mut();
            if !inner.ready || !inner.can_operate || inner.simulated == Some(inner.version) {
                return;
            }
            inner.simulated = Some(inner.version);
        }
        if self.has_timer(SIMULATION_TIMER) || !self.read(has_simulated_work) {
            return;
        }
        self.set_timer(SIMULATION_TIMER, self.now() + SIMULATION_MS, |this| {
            this.change_if(simulated::tick);
        });
    }

    fn now(&self) -> i64 {
        self.0.borrow().now
    }

    fn new_id(&self) -> String {
        (self.0.borrow_mut().ids)()
    }

    /// Changes the document and has it saved.
    fn change<R>(&self, change: impl FnOnce(&mut State, &mut Stamp) -> R) -> R {
        let result = self.apply(change);
        self.changed();
        result
    }

    /// Like [`Self::change`], for a change that says whether it did anything.
    fn change_if(&self, change: impl FnOnce(&mut State, &mut Stamp) -> bool) -> bool {
        let did = self.apply(change);
        if did {
            self.changed();
        }
        did
    }

    fn apply<R>(&self, change: impl FnOnce(&mut State, &mut Stamp) -> R) -> R {
        let mut inner = self.0.borrow_mut();
        let Inner {
            state, ids, now, ..
        } = &mut *inner;
        let at = iso(*now);
        let mut stamp = Stamp {
            at: &at,
            ids: ids.as_mut(),
        };
        change(state, &mut stamp)
    }

    fn changed(&self) {
        let mut inner = self.0.borrow_mut();
        let state = &mut inner.state;
        return_left_cards(state);
        arrive_returned_cards(state);
        number_cards(state);
        retain(state);
        inner.version += 1;
        inner.recheck = true;
        let out = work_out_ids(&inner.state);
        let ended = inner.work_out.iter().any(|id| !out.contains(id));
        inner.work_out = out;
        drop(inner);
        self.save_soon(ended);
    }

    /// `isTeamHeldSinceStart`. A lone agent's chat is never held.
    pub fn is_held(&self, group_id: &str) -> bool {
        let inner = self.0.borrow();
        inner
            .state
            .group(group_id)
            .is_some_and(|group| !group.is_deleted())
            && !inner.released.contains(group_id)
    }

    /// `holdFollowUp`: runs it now, or once the user lets a held team go.
    fn follow_up(&self, group_id: &str, run: impl FnOnce(&Self) + 'static) {
        if self.is_held(group_id) {
            let mut inner = self.0.borrow_mut();
            let held = inner.held_follow_ups.entry(group_id.into()).or_default();
            held.push(Box::new(run));
        } else {
            run(self);
        }
    }

    fn group(&self, id: &str) -> Option<Group> {
        self.read(|state| state.group(id).cloned())
    }

    fn tell(&self, notice: Notice) {
        self.0.borrow_mut().effects.push(Effect::Tell(notice));
    }
}

fn may_answer_late(request: &super::state::Request) -> bool {
    matches!(request.status.as_str(), "failed" | "stopped") && request.last_failure.is_none()
}

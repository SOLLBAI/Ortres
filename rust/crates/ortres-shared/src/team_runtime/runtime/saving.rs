//! Reading the project's document from the server and saving it there.

use std::collections::HashSet;

use serde_json::Value;

use super::super::deletion::{
    next_purge, purge_deleted_groups, purged_member_sessions, purged_session_thread_ids,
};
use super::super::requests::fail_stranded_handoffs;
use super::super::saving::{
    SAVE_MAX_LENGTH, SAVE_MAX_WAIT_MS, SAVE_WAIT_MS, fit_save_json, log_marks, work_out_ids,
};
use super::super::state::{State, empty, parse};
use super::super::sync::{
    Base, manager_turn_group_ids, merge_from_server, reconcile, rollback_workflow,
};
use super::exec::Lane;
use super::{Call, CallError, Inner, Notice, Runtime, SAVE_TIMER};

const SAVE_CONFLICT_RETRIES: u32 = 5;
const PURGE_TIMER: &str = "purge";

/// The server's document. `None` when it could not be read, or by this version.
struct Read {
    state: Option<State>,
    revision: Option<Value>,
}

impl Runtime {
    /// Reads the document for the first time. A read that fails never lets this client save over
    /// it, and nothing starts before it: call it again.
    pub fn open(&self, now: i64) {
        self.at(now, |this| {
            let runtime = this.clone();
            this.spawn(async move { runtime.first_read().await });
        });
    }

    async fn first_read(&self) {
        let lane = self.lane().await;
        if self.is_ready() {
            return;
        }
        let root = self.0.borrow().root.clone();
        // What a closed app left unfinished waits for the document and for whether this is git.
        let git = self.call(Call::GitStatus { folder: root }).await;
        let Some(read) = self.read_server().await else {
            return;
        };
        let is_new = read.state.is_none();
        {
            let mut inner = self.0.borrow_mut();
            inner.git = git.is_ok_and(|status| status["isRepo"] == true);
            let state = read.state.unwrap_or_else(|| empty(&inner.state.project_id));
            inner.revision = read.revision;
            inner.confirmed = log_marks(&state);
            inner.base = Base::of(&state);
            inner.work_out = work_out_ids(&state);
            inner.state = state;
            inner.ready = true;
            inner.recheck = true;
            inner.version += 1;
            // An empty project gets its first copy now.
            inner.saved = inner.version - u64::from(is_new);
        }
        drop(lane);
        if !self.0.borrow().can_operate {
            return;
        }
        if is_new {
            self.save_soon(true);
        }
        self.purge();
        self.change_if(fail_stranded_handoffs);
        self.renew_leases();
    }

    async fn read_server(&self) -> Option<Read> {
        let answer = self.call(Call::Load).await.ok()?;
        let revision = [&answer["revision"], &answer["updatedAt"]]
            .into_iter()
            .find(|revision| !revision.is_null())
            .cloned();
        let state = match answer["state"].as_str() {
            None => None,
            Some(raw) => {
                let project = self.read(|state| state.project_id.clone());
                Some(parse(raw, &project)?)
            }
        };
        Some(Read { state, revision })
    }

    /// Reads the document again and takes what other clients changed in it.
    pub fn refresh(&self, now: i64) {
        self.at(now, |this| {
            if this.is_ready() && !std::mem::replace(&mut this.0.borrow_mut().refresh_waits, true) {
                let runtime = this.clone();
                this.spawn(async move {
                    let lane = runtime.lane().await;
                    runtime.0.borrow_mut().refresh_waits = false;
                    runtime.take_server_copy(&lane, &HashSet::new()).await;
                });
            }
        });
    }

    /// `refreshFromServer`: the teams in `scope` take what their manager's tools wrote.
    pub(super) async fn take_server_copy(&self, _: &Lane, scope: &HashSet<String>) -> bool {
        let Some(read) = self.read_server().await else {
            return false;
        };
        let same = read.revision.is_some() && read.revision == self.0.borrow().revision;
        let Some(remote) = read.state.filter(|_| !same) else {
            return same;
        };
        let mut inner = self.0.borrow_mut();
        let base = std::mem::take(&mut inner.base);
        let Inner { state, mine, .. } = &mut *inner;
        let stood = reconcile(state, &base, &remote, mine);
        if !scope.is_empty() {
            merge_from_server(&mut inner.state, &remote, Some(scope));
        }
        inner.base = Base::of(&remote);
        inner.confirmed = log_marks(&remote);
        inner.revision = read.revision;
        inner.work_out = work_out_ids(&inner.state);
        inner.recheck = true;
        let clean = inner.version == inner.saved;
        inner.version += 1;
        if clean && !stood {
            inner.saved = inner.version;
        }
        drop(inner);
        if stood {
            self.save_soon(false);
        }
        true
    }

    /// Saves after a quiet moment, or at once when work ended: the server refuses a hand-off to a
    /// member it still sees as busy.
    pub(super) fn save_soon(&self, at_once: bool) {
        let inner = self.0.borrow();
        if !inner.ready || !inner.can_operate {
            return;
        }
        let now = inner.now;
        let first = inner.first_unsaved.unwrap_or(now);
        drop(inner);
        self.0.borrow_mut().first_unsaved = Some(first);
        let due = if at_once {
            now
        } else {
            (now + SAVE_WAIT_MS).min(first + SAVE_MAX_WAIT_MS)
        };
        if due > now {
            self.set_timer(SAVE_TIMER, due, |this| {
                let runtime = this.clone();
                this.spawn(async move { runtime.save_now().await });
            });
        } else {
            self.clear_timer(SAVE_TIMER);
            let runtime = self.clone();
            self.spawn(async move { runtime.save_now().await });
        }
    }

    /// Saves what the server does not have yet, for a host that is about to close.
    pub fn flush(&self, now: i64) {
        self.at(now, |this| {
            if this.is_ready() && this.has_unsaved() {
                this.save_soon(true);
            }
        });
    }

    pub(super) async fn save_now(&self) {
        let lane = self.lane().await;
        // A save that waited behind another often finds its changes saved with it.
        if !self.is_ready() || !self.has_unsaved() || !self.0.borrow().can_operate {
            return;
        }
        self.clear_timer(SAVE_TIMER);
        // While a manager's turn runs, its tools write the same document.
        let scope = self.read(manager_turn_group_ids);
        if !scope.is_empty() {
            self.take_server_copy(&lane, &scope).await;
        }
        let mut result = self.try_save().await;
        for _ in 0..SAVE_CONFLICT_RETRIES {
            // Another client or a manager's tool saved first.
            if !result
                .as_ref()
                .is_err_and(|error| error.message.contains("revision"))
                || !self.take_server_copy(&lane, &scope).await
            {
                break;
            }
            result = self.try_save().await;
        }
        if let Err(error) = &result
            && error.workflow_locked
            && let Some(Read {
                state: Some(remote),
                revision,
            }) = self.read_server().await
        {
            {
                let mut inner = self.0.borrow_mut();
                rollback_workflow(&mut inner.state, &remote);
                inner.revision = revision;
                inner.version += 1;
            }
            self.tell(Notice::WorkflowUndone(error.message.clone()));
            result = self.try_save().await;
        }
        let failed = result.is_err();
        let told = std::mem::replace(&mut self.0.borrow_mut().save_failed, failed);
        if let Err(error) = result
            && !told
        {
            self.tell(Notice::SaveFailed(error.message));
        }
    }

    async fn try_save(&self) -> Result<(), CallError> {
        let (version, confirmed, base, call) = {
            let inner = self.0.borrow();
            let json = fit_save_json(&inner.state, &inner.confirmed, SAVE_MAX_LENGTH)
                .ok_or_else(CallError::default)?;
            (
                inner.version,
                log_marks(&inner.state),
                Base::of(&inner.state),
                Call::Save {
                    state: json,
                    revision: inner.revision.clone(),
                },
            )
        };
        self.0.borrow_mut().first_unsaved = None;
        let answer = self.call(call).await?;
        let mut inner = self.0.borrow_mut();
        inner.revision = Some(answer["revision"].clone()).filter(|revision| !revision.is_null());
        inner.confirmed = confirmed;
        inner.base = base;
        inner.saved = version;
        Ok(())
    }

    /// Clears the deleted teams whose hour to undo is over, with their sessions when the user
    /// asked for that, and sets the timer for the next one.
    pub(super) fn purge(&self) {
        let now = self.now();
        let threads = self.read(|state| purged_session_thread_ids(state, now));
        for thread_id in threads {
            self.send_off(Call::DeleteThread { thread_id });
        }
        if self.0.borrow().git {
            let members = self.read(|state| purged_member_sessions(state, now));
            if !members.is_empty() {
                self.tell(Notice::Cleared(members));
            }
        }
        self.change_if(|state, stamp| purge_deleted_groups(state, now, stamp.at));
        self.time_next_purge();
    }

    pub(super) fn time_next_purge(&self) {
        match self.read(next_purge) {
            Some(due) => self.set_timer(PURGE_TIMER, due, Self::purge),
            None => self.clear_timer(PURGE_TIMER),
        }
    }
}

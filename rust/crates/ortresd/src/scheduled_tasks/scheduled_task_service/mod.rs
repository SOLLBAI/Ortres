//! `apps/server/src/scheduledTasks/ScheduledTaskService.ts`.

#![allow(dead_code)]

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use jiff::tz::TimeZone;
use ortres_orchestration::sql_client::{Clock, SqlClient};
use ortres_orchestration::thread_launch_service::ThreadLaunchWorkspaceStrategy;
use rusqlite::params;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::watch;

use crate::policy::managed_policy::{ManagedPolicy, PolicyCapability, denied_by};
use crate::scheduled_tasks::schedule::{
    DateTime, ScheduledTaskSchedule, is_same_schedule, next_scheduled_run_at,
};
use crate::scheduling::scheduler::Scheduler;

mod deliveries;
mod inputs;
pub mod rpc;
mod run;
mod scope;
mod store;
#[cfg(test)]
mod tests;
mod types;
mod webhook;

pub use inputs::*;
#[allow(unused_imports)]
pub use run::{RunNowResult, list_due_tasks};
pub use scope::Scope;
#[allow(unused_imports)]
pub use store::WEBHOOK_ROUTE_PREFIX;
pub use types::*;
pub use webhook::{WebhookTriggerRequest, WebhookTriggerResult};

/// `ScheduledTaskWebhookOrigin`: the relay's hook base URL, when this server has one.
pub type WebhookOrigin = Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync>;

/// `scheduledTaskIdForCommand`.
pub fn scheduled_task_id_for_command(command_id: &str) -> String {
    format!("scheduled-task:{command_id}")
}

/// `relayHookBaseUrl`.
pub fn relay_hook_base_url(relay_url: &str, tunnel_name: Option<&str>) -> Option<String> {
    let endpoint_key = tunnel_name?.split('-').next_back()?;
    let relay_url = relay_url.trim_end_matches('/');
    let hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
    if relay_url.is_empty() || endpoint_key.len() != 16 || !endpoint_key.bytes().all(hex) {
        return None;
    }
    Some(format!("{relay_url}/v1/hooks/{endpoint_key}"))
}

/// What `make` closes over.
pub struct ScheduledTaskServices {
    pub sql: SqlClient,
    pub threads: Arc<dyn ScheduledTaskThreads>,
    pub folders: Arc<dyn ScheduledTaskFolders>,
    pub secrets: Arc<dyn ScheduledTaskSecrets>,
    /// `None` leaves the ticks to the caller.
    pub scheduler: Option<Scheduler>,
    pub policy: Arc<ManagedPolicy>,
    pub webhook_origin: WebhookOrigin,
    pub clock: Clock,
    /// The server's zone, which fixed times are read in.
    pub time_zone: TimeZone,
}

/// `ScheduledTaskListResult`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTaskList {
    pub tasks: Vec<ScheduledTask>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `new Date(millis).toISOString()`, of every instant a `Date` holds: years outside 0000-9999
/// take a sign and six digits. `None` is what a `Date` refuses.
fn format_iso(millis: i64) -> Option<String> {
    if millis.unsigned_abs() > 8_640_000_000_000_000 {
        return None;
    }
    let of_day = millis.rem_euclid(86_400_000);
    // Howard Hinnant's `civil_from_days`.
    let days = millis.div_euclid(86_400_000) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * from_march + 2) / 5 + 1;
    let month = if from_march < 10 {
        from_march + 3
    } else {
        from_march - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        format!("{year:+07}")
    };
    Some(format!(
        "{year}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1_000 % 60,
        of_day % 1_000
    ))
}

struct Inner {
    services: ScheduledTaskServices,
    /// Why webhook tasks do not run, when the managed policy refuses them.
    webhook_policy_block: Option<String>,
    memory: Mutex<webhook::Memory>,
    active_runs: Mutex<HashSet<String>>,
    due_tasks: Mutex<ortres_shared::due_hint::DueHint>,
    /// Counts the changes; a slow subscriber only sees the newest.
    changes: watch::Sender<u64>,
    scope: Weak<Scope>,
}

/// `ScheduledTaskService`. Dropping it stops its ticks and the work it started.
pub struct ScheduledTaskService {
    inner: Arc<Inner>,
    _ticks: Vec<Box<dyn std::any::Any + Send + Sync>>,
    scope: Arc<Scope>,
}

/// The message `managedRuntimeModeDenial` answers for a mode above the policy's ceiling.
pub(crate) fn runtime_mode_denial(policy: &ManagedPolicy, mode: &str) -> Option<String> {
    const MODES: [(&str, &str); 4] = [
        ("approval-required", "Supervised"),
        ("auto-accept-edits", "Auto-accept edits"),
        ("auto", "Auto"),
        ("full-access", "Full access"),
    ];
    let summary = policy.summary.as_ref()?;
    let ceiling = summary["limits"]["maxRuntimeMode"].as_str()?;
    let rank = |mode: &str| MODES.iter().position(|(literal, _)| *literal == mode);
    if rank(mode)? <= rank(ceiling)? {
        return None;
    }
    let label = MODES.get(rank(ceiling)?)?.1;
    let organization = summary["organization"].as_str().unwrap_or_default();
    Some(format!("{organization} limits threads to {label}."))
}

impl Inner {
    fn now(&self) -> i64 {
        (self.services.clock)()
    }

    fn now_iso(&self) -> String {
        format_iso(self.now()).unwrap_or_default()
    }

    /// `nextRunAt`.
    fn next_run_at(
        &self,
        enabled: bool,
        schedule: &ScheduledTaskSchedule,
        from: i64,
    ) -> Option<String> {
        if !enabled {
            return None;
        }
        // An interval can reach past the dates that can be written; it has no next run.
        next_scheduled_run_at(schedule, DateTime(from), &self.services.time_zone)
            .and_then(|next| format_iso(next.0))
    }

    /// `requireFutureOnce`.
    fn require_future_once(
        &self,
        enabled: bool,
        schedule: &ScheduledTaskSchedule,
        now: i64,
        task_id: &str,
    ) -> Result<(), ScheduledTaskError> {
        if enabled
            && matches!(schedule, ScheduledTaskSchedule::Once { .. })
            && self.next_run_at(true, schedule, now).is_none()
        {
            return Err(ScheduledTaskError::new(
                "The run time has passed. Pick a time in the future.",
            )
            .task(task_id));
        }
        Ok(())
    }

    /// `notifyChanged`: every write that can change `next_run_at`, enabled or run state.
    fn notify_changed(&self) {
        lock(&self.due_tasks).invalidate();
        self.changes.send_modify(|count| *count += 1);
    }

    fn with_policy(&self, mut task: ScheduledTask) -> ScheduledTask {
        if matches!(task.schedule, ScheduledTaskSchedule::Webhook { .. }) {
            task.blocked_by_policy
                .clone_from(&self.webhook_policy_block);
        }
        task
    }

    async fn webhook_origin(&self) -> Option<String> {
        (self.services.webhook_origin)().await
    }

    async fn list_tasks(&self) -> Result<Vec<ScheduledTask>, String> {
        let rows = self
            .services
            .sql
            .read(store::select_all_rows)
            .await
            .map_err(|error| error.to_string())?;
        let origin = self.webhook_origin().await;
        rows.iter()
            .map(|row| {
                store::decode_row(row, origin.as_deref())
                    .map(|task| self.with_policy(task))
                    .map_err(|error| error.message)
            })
            .collect()
    }

    async fn list(&self) -> Result<ScheduledTaskList, ScheduledTaskError> {
        let tasks = self.list_tasks().await.map_err(|cause| {
            ScheduledTaskError::new("Could not list schedule tasks.").cause(cause)
        })?;
        Ok(ScheduledTaskList {
            tasks,
            // Always sent, as Node does. jiff has no name for a zone from a POSIX `TZ` string, a
            // fixed offset or an unreadable `/etc/localtime`.
            time_zone: Some(
                self.services
                    .time_zone
                    .iana_name()
                    .unwrap_or("Etc/Unknown")
                    .to_owned(),
            ),
        })
    }

    async fn rows_of(&self, id: &str) -> Result<Vec<store::Row>, ScheduledTaskError> {
        self.services
            .sql
            .read(|connection| store::get_rows(connection, id))
            .await
            .map_err(|cause| {
                ScheduledTaskError::new("Could not load schedule task.")
                    .task(id)
                    .cause(cause)
            })
    }

    /// `findTask`.
    async fn find_task(&self, id: &str) -> Result<Option<ScheduledTask>, ScheduledTaskError> {
        let rows = self.rows_of(id).await?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let origin = self.webhook_origin().await;
        Ok(Some(
            self.with_policy(store::decode_row(row, origin.as_deref())?),
        ))
    }

    /// `loadTask`.
    async fn load_task(&self, id: &str) -> Result<ScheduledTask, ScheduledTaskError> {
        self.find_task(id)
            .await?
            .ok_or_else(|| ScheduledTaskError::new("Schedule task not found.").task(id))
    }

    /// `newWebhookToken`.
    fn new_webhook_token(&self) -> Result<String, ScheduledTaskError> {
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes).map_err(|cause| {
            ScheduledTaskError::new("Could not generate webhook token.").cause(cause)
        })?;
        Ok(ortres_forge::auth_utils::base64_url_encode(bytes))
    }

    /// The webhook columns of a save of a webhook task.
    async fn webhook_columns(
        &self,
        input: &ScheduledTaskUpsertInput,
        id: &str,
        exists: bool,
    ) -> Result<store::WebhookColumns, ScheduledTaskError> {
        let UpsertSchedule::Webhook { signature, .. } = &input.schedule else {
            return Ok(store::WebhookColumns {
                token: None,
                secret: None,
                secret_changed: true,
            });
        };
        let existing = if exists {
            self.rows_of(id)
                .await?
                .into_iter()
                .next()
                .map(|row| (row.webhook_token, row.webhook_secret))
        } else {
            None
        };
        let token = match existing.as_ref().and_then(|(token, _)| token.clone()) {
            Some(token) => token,
            None => self.new_webhook_token()?,
        };
        let stored = existing.as_ref().and_then(|(_, secret)| secret.clone());
        // A `secretRef` is a value the user entered for an agent; this save consumes it, so it
        // cannot be used again. A replay of a save that already used it keeps the secret that
        // save stored.
        let replay = input.command_id.is_some() && stored.is_some();
        let reference = signature
            .as_ref()
            .and_then(|signature| signature.secret_ref.as_deref());
        // A ref, when given, is the only source: a plain secret sent alongside it must not
        // replace what a replayed save stored.
        let provided = match reference {
            Some(reference) => match self
                .services
                .secrets
                .consume(reference, &input.project_id)
                .await
            {
                Ok(secret) => Some(secret),
                Err(_) if replay => None,
                Err(message) => return Err(ScheduledTaskError::new(message).task(id)),
            },
            None => signature
                .as_ref()
                .and_then(|signature| signature.secret.clone()),
        };
        let secret_changed = signature.is_none() || provided.is_some() || existing.is_none();
        let secret = signature.as_ref().and_then(|_| provided.or(stored));
        if signature.is_some() && secret.is_none() {
            return Err(ScheduledTaskError::new(
                "A webhook signature check needs a signing secret.",
            )
            .task(id));
        }
        Ok(store::WebhookColumns {
            token: Some(token),
            secret,
            secret_changed,
        })
    }

    async fn upsert(
        &self,
        input: ScheduledTaskUpsertInput,
    ) -> Result<ScheduledTask, ScheduledTaskError> {
        // A webhook task the policy blocks can still be edited while it is off.
        if input.enabled
            && matches!(input.schedule, UpsertSchedule::Webhook { .. })
            && let Some(block) = &self.webhook_policy_block
        {
            let error = ScheduledTaskError::new(block.clone());
            return Err(match &input.id {
                Some(id) => error.task(id),
                None => error,
            });
        }
        let now = self.now();
        let id = match (&input.id, &input.command_id) {
            (Some(id), _) => id.clone(),
            (None, Some(command_id)) => scheduled_task_id_for_command(command_id),
            (None, None) => format!("scheduled-task:{}", uuid::Uuid::new_v4()),
        };
        // Looked up by the resolved id so idempotent creates keep their run history, and so real
        // load failures propagate instead of silently resetting an existing row.
        let existing = self.find_task(&id).await?;
        let existing = existing.as_ref();
        // Clients that predate thread modes send none, and may send a thread loaded before the
        // first run bound one. An edit keeps the stored mode; binding a thread to a new-thread
        // task continues it.
        let thread_mode = input.thread_mode.unwrap_or_else(|| {
            let stored = existing.map_or(ThreadMode::NewThread, scheduled_task_thread_mode);
            if stored == ThreadMode::NewThread && input.thread_id.is_some() {
                ThreadMode::Continue
            } else {
                stored
            }
        });
        let stored_thread = existing.and_then(|task| task.thread_id.clone());
        let kept_thread = input.thread_id.clone().or_else(|| {
            if input.unbind_thread {
                None
            } else {
                stored_thread.clone()
            }
        });
        // A bound thread belongs to its project, so moving the task leaves it for a new one.
        let moved_off_thread = existing.is_some_and(|task| {
            task.project_id != input.project_id && kept_thread == task.thread_id
        });
        let thread_id = if thread_mode == ThreadMode::NewThread || moved_off_thread {
            None
        } else {
            kept_thread
        };
        // An unchanged destination is not rechecked, so a task on an archived thread stays
        // editable.
        if let Some(thread_id) = &thread_id
            && Some(thread_id) != stored_thread.as_ref()
        {
            self.require_destination_thread(thread_id, &input.project_id, &id)
                .await?;
        }
        // Refused on save rather than at run time; a disabled task can still be saved. A task
        // bound to a thread runs in that thread's mode, which the orchestrator checks instead.
        // Checked before the save consumes a webhook secret.
        if input.enabled
            && thread_id.is_none()
            && let Some(denial) =
                runtime_mode_denial(&self.services.policy, input.runtime_mode.as_str())
        {
            return Err(ScheduledTaskError::new(denial).task(&id));
        }
        let schedule = self.saved_schedule(&input.schedule, existing);
        let webhook = self
            .webhook_columns(&input, &id, existing.is_some())
            .await?;
        // A folder that is not a Git repository, Scratch included, cannot hold a worktree.
        let mut workspace_strategy = input.workspace_strategy.clone();
        if matches!(
            workspace_strategy,
            ThreadLaunchWorkspaceStrategy::Worktree { .. }
        ) {
            let unread = |cause: String| {
                ScheduledTaskError::new("Could not read the project's folder.")
                    .task(&id)
                    .cause(cause)
            };
            let folders = &self.services.folders;
            if folders
                .is_scratch_project(&input.project_id)
                .await
                .map_err(unread)?
                || self
                    .services
                    .threads
                    .is_non_git_project(&input.project_id)
                    .await
                    .map_err(unread)?
            {
                workspace_strategy = ThreadLaunchWorkspaceStrategy::Root { branch: None };
            }
        }
        // Editing a title or prompt must not postpone (or resurrect) a due run: only schedule and
        // enabled changes restart the clock.
        let unchanged = existing.filter(|task| {
            task.enabled == input.enabled && is_same_schedule(&task.schedule, &schedule)
        });
        if unchanged.is_none() {
            self.require_future_once(input.enabled, &schedule, now, &id)?;
        }
        let now_iso = format_iso(now).unwrap_or_default();
        let next_run_at = match unchanged {
            Some(task) => task.next_run_at.clone(),
            None => self.next_run_at(input.enabled, &schedule, now),
        };
        let task = ScheduledTask {
            id: id.clone(),
            title: input.title.clone(),
            prompt: input.prompt.clone(),
            enabled: input.enabled,
            schedule,
            project_id: input.project_id.clone(),
            thread_id: thread_id.clone(),
            thread_mode: Some(thread_mode),
            workspace_strategy,
            model_selection: input.model_selection.clone(),
            runtime_mode: input.runtime_mode,
            interaction_mode: input.interaction_mode,
            created_by: existing
                .map(|task| task.created_by.clone())
                .or_else(|| input.created_by.clone())
                .unwrap_or_else(|| "user".to_owned()),
            creation_source: input
                .creation_source
                .clone()
                .unwrap_or_else(|| "web".to_owned()),
            created_at: existing.map_or_else(|| now_iso.clone(), |task| task.created_at.clone()),
            updated_at: now_iso,
            next_run_at,
            last_run_at: existing.and_then(|task| task.last_run_at.clone()),
            last_run_status: existing.map_or(RunStatus::Never, |task| task.last_run_status),
            last_run_error: existing.and_then(|task| task.last_run_error.clone()),
            run_count: existing.map_or(0, |task| task.run_count),
            webhook: None,
            blocked_by_policy: None,
        };
        let unbound = if thread_id.is_none() && input.unbind_thread {
            stored_thread.as_deref()
        } else {
            None
        };
        let saved = self
            .services
            .sql
            .run(|connection| {
                store::save_task(
                    connection,
                    &task,
                    input.require_existing,
                    unchanged.map(|task| &task.schedule),
                    unbound,
                    &webhook,
                )
            })
            .await
            .map_err(|cause| {
                ScheduledTaskError::new("Could not save schedule task.")
                    .task(&id)
                    .cause(cause)
            })?;
        if !saved {
            return Err(ScheduledTaskError::new("Schedule task not found.").task(&id));
        }
        self.notify_changed();
        Ok(self.find_task(&id).await?.unwrap_or(task))
    }

    /// The schedule a save writes.
    fn saved_schedule(
        &self,
        input: &UpsertSchedule,
        existing: Option<&ScheduledTask>,
    ) -> ScheduledTaskSchedule {
        match input {
            UpsertSchedule::Timed(ScheduledTaskSchedule::Once { run_at }) => {
                ScheduledTaskSchedule::Once {
                    run_at: ortres_shared::date_parse::date_parse(run_at)
                        .and_then(format_iso)
                        .unwrap_or_else(|| run_at.clone()),
                }
            }
            UpsertSchedule::Timed(schedule) => schedule.clone(),
            UpsertSchedule::Webhook {
                signature,
                max_delivery_age_minutes,
                dedupe,
                filters,
            } => {
                let (stored_dedupe, stored_filters) = match existing.map(|task| &task.schedule) {
                    Some(ScheduledTaskSchedule::Webhook {
                        dedupe, filters, ..
                    }) => (dedupe.clone(), filters.clone()),
                    _ => (None, None),
                };
                ScheduledTaskSchedule::Webhook {
                    signature: signature.as_ref().map(|upsert| {
                        let mut signature = upsert.signature.clone();
                        signature.header = signature.header.to_lowercase();
                        signature
                    }),
                    max_delivery_age_minutes: Some(*max_delivery_age_minutes),
                    dedupe: dedupe.clone().or(stored_dedupe),
                    // Omitted keeps the stored filters, so a client that predates them can
                    // re-save a task without clearing them.
                    filters: filters
                        .clone()
                        .or(stored_filters)
                        .filter(|filters| !filters.is_empty()),
                }
            }
        }
    }

    /// `requireDestinationThread`.
    async fn require_destination_thread(
        &self,
        thread_id: &str,
        project_id: &str,
        task_id: &str,
    ) -> Result<(), ScheduledTaskError> {
        let refused = |message: &str| ScheduledTaskError::new(message).task(task_id);
        let thread = self
            .services
            .threads
            .get_thread_shell(thread_id)
            .await
            .map_err(|cause| refused("Could not read the destination thread.").cause(cause))?;
        let Some(thread) = thread.filter(|thread| thread["deletedAt"].is_null()) else {
            return Err(refused("That thread no longer exists."));
        };
        if !thread["archivedAt"].is_null() {
            return Err(refused(
                "That thread is archived. Unarchive it or pick another destination.",
            ));
        }
        if thread["projectId"] != project_id {
            return Err(refused("That thread belongs to a different project."));
        }
        Ok(())
    }

    async fn set_enabled(
        &self,
        id: &str,
        enabled: bool,
    ) -> Result<ScheduledTask, ScheduledTaskError> {
        let existing = self.load_task(id).await?;
        if existing.enabled == enabled {
            return Ok(existing);
        }
        if enabled
            && matches!(existing.schedule, ScheduledTaskSchedule::Webhook { .. })
            && let Some(block) = &self.webhook_policy_block
        {
            return Err(ScheduledTaskError::new(block.clone()).task(id));
        }
        if enabled
            && existing.thread_id.is_none()
            && let Some(denial) =
                runtime_mode_denial(&self.services.policy, existing.runtime_mode.as_str())
        {
            return Err(ScheduledTaskError::new(denial).task(id));
        }
        let now = self.now();
        self.require_future_once(enabled, &existing.schedule, now, id)?;
        let next = self.next_run_at(enabled, &existing.schedule, now);
        let now_iso = format_iso(now).unwrap_or_default();
        // The row count makes a task deleted since the load a visible error, not a false success.
        let updated = self
            .services
            .sql
            .run(|connection| {
                connection.execute(
                    "UPDATE scheduled_tasks
          SET enabled = ?1,
              next_run_at = ?2,
              updated_at = ?3
          WHERE task_id = ?4",
                    params![i64::from(enabled), next, now_iso, id],
                )
            })
            .await
            .map_err(|cause| {
                ScheduledTaskError::new("Could not update schedule task.")
                    .task(id)
                    .cause(cause)
            })?;
        if updated == 0 {
            return Err(ScheduledTaskError::new("Schedule task not found.").task(id));
        }
        self.notify_changed();
        Ok(ScheduledTask {
            enabled,
            next_run_at: next,
            updated_at: now_iso,
            ..existing
        })
    }

    /// `deleteRow`, `forgetWebhookTask` and the notification.
    async fn delete(&self, id: &str) -> Result<(), ScheduledTaskError> {
        let sql = &self.services.sql;
        sql.with_transaction(async {
            sql.run(|connection| {
                connection.execute(
                    "DELETE FROM scheduled_task_webhook_deliveries WHERE task_id = ?1",
                    params![id],
                )?;
                connection.execute(
                    "DELETE FROM scheduled_tasks WHERE task_id = ?1",
                    params![id],
                )
            })
            .await
        })
        .await
        .map_err(|cause: rusqlite::Error| {
            ScheduledTaskError::new("Could not delete schedule task.")
                .task(id)
                .cause(cause)
        })?;
        lock(&self.memory).forget(id);
        self.notify_changed();
        Ok(())
    }

    async fn delete_for_thread(&self, thread_id: &str) -> Result<(), ScheduledTaskError> {
        let sql = &self.services.sql;
        // The current binding is checked in the transaction: a task may have been unbound or
        // moved since the thread's deletion queued this cleanup.
        let removed: Vec<String> = sql
            .with_transaction(async {
                sql.run(|connection| {
                    connection.execute(
                        "DELETE FROM scheduled_task_webhook_deliveries
            WHERE task_id IN (SELECT task_id FROM scheduled_tasks WHERE thread_id = ?1)",
                        params![thread_id],
                    )?;
                    connection
                        .prepare(
                            "DELETE FROM scheduled_tasks WHERE thread_id = ?1 RETURNING task_id",
                        )?
                        .query_map(params![thread_id], |row| row.get(0))?
                        .collect()
                })
                .await
            })
            .await
            .map_err(|cause: rusqlite::Error| {
                ScheduledTaskError::new("Could not delete thread's schedule tasks.").cause(cause)
            })?;
        for id in &removed {
            lock(&self.memory).forget(id);
        }
        if !removed.is_empty() {
            self.notify_changed();
        }
        Ok(())
    }

    async fn move_thread_tasks(
        &self,
        thread_ids: &[String],
        project_id: &str,
    ) -> Result<(), ScheduledTaskError> {
        if thread_ids.is_empty() {
            return Ok(());
        }
        let marks = vec!["?"; thread_ids.len()].join(", ");
        let statement = format!(
            "UPDATE scheduled_tasks SET project_id = ?
        WHERE project_id != ? AND thread_id IN ({marks})"
        );
        let moved = self
            .services
            .sql
            .run(|connection| {
                let values = [project_id, project_id]
                    .into_iter()
                    .chain(thread_ids.iter().map(String::as_str));
                connection.execute(&statement, rusqlite::params_from_iter(values))
            })
            .await
            .map_err(|cause| {
                ScheduledTaskError::new("Could not move the thread's schedule tasks.").cause(cause)
            })?;
        if moved > 0 {
            self.notify_changed();
        }
        Ok(())
    }

    async fn rotate_webhook_token(&self, id: &str) -> Result<ScheduledTask, ScheduledTaskError> {
        let task = self.load_task(id).await?;
        if !matches!(task.schedule, ScheduledTaskSchedule::Webhook { .. }) {
            return Err(ScheduledTaskError::new("Only webhook tasks have a URL token.").task(id));
        }
        let token = self.new_webhook_token()?;
        let now_iso = self.now_iso();
        // Matching `created_at` keeps a rotation from landing on a task deleted and recreated
        // under the same id since it was loaded.
        let updated = self
            .services
            .sql
            .run(|connection| {
                connection.execute(
                    "UPDATE scheduled_tasks
          SET webhook_token = ?1, updated_at = ?2
          WHERE task_id = ?3 AND created_at = ?4",
                    params![token, now_iso, id, task.created_at],
                )
            })
            .await
            .map_err(|cause| {
                ScheduledTaskError::new("Could not rotate webhook token.")
                    .task(id)
                    .cause(cause)
            })?;
        if updated == 0 {
            return Err(ScheduledTaskError::new("Schedule task was deleted or replaced.").task(id));
        }
        self.notify_changed();
        self.load_task(id).await
    }
}

impl ScheduledTaskService {
    /// `layer`: recovers the runs a restart cut, then registers both ticks.
    pub async fn layer(services: ScheduledTaskServices) -> Self {
        let webhook_policy_block = denied_by(&services.policy, PolicyCapability::WebhookTasks)
            .map(|organization| format!("{organization}'s policy does not allow webhook tasks."));
        let scope = Arc::new(Scope::default());
        let inner = Arc::new(Inner {
            services,
            webhook_policy_block,
            memory: Mutex::default(),
            active_runs: Mutex::default(),
            due_tasks: Mutex::new(ortres_shared::due_hint::make()),
            changes: watch::Sender::new(0),
            scope: Arc::downgrade(&scope),
        });
        inner.recover_interrupted_runs().await;
        let mut ticks: Vec<Box<dyn std::any::Any + Send + Sync>> = Vec::new();
        if let Some(scheduler) = &inner.services.scheduler {
            let due = Arc::clone(&inner);
            ticks.push(Box::new(
                scheduler
                    .register("scheduled-tasks", move || {
                        let inner = Arc::clone(&due);
                        async move {
                            inner.run_due_tasks().await.inspect_err(|cause| {
                                tracing::warn!(?cause, "Scheduled task tick failed");
                            })
                        }
                    })
                    .await,
            ));
            let pending = Arc::clone(&inner);
            ticks.push(Box::new(
                scheduler
                    .register("webhook-coalescing", move || {
                        let inner = Arc::clone(&pending);
                        async move {
                            inner
                                .dispatch_pending_webhooks()
                                .await
                                .inspect_err(|cause| {
                                    tracing::warn!(?cause, "Scheduled task tick failed");
                                })
                        }
                    })
                    .await,
            ));
        }
        Self {
            inner,
            _ticks: ticks,
            scope,
        }
    }

    pub async fn list(&self) -> Result<ScheduledTaskList, ScheduledTaskError> {
        self.inner.list().await
    }

    /// `subscribeList`: the list now, then after each change.
    pub fn subscribe_list(
        &self,
    ) -> BoxStream<'static, Result<ScheduledTaskList, ScheduledTaskError>> {
        // Subscribed before the first read, so a change during it is not lost.
        let changes = self.inner.changes.subscribe();
        let inner = Arc::clone(&self.inner);
        stream::unfold(
            (inner, changes, true),
            |(inner, mut changes, first)| async move {
                if !first && changes.changed().await.is_err() {
                    return None;
                }
                let list = inner.list().await;
                Some((list, (inner, changes, false)))
            },
        )
        .boxed()
    }

    /// One value now, then one after each change.
    pub fn changes(&self) -> BoxStream<'static, ()> {
        let changes = self.inner.changes.subscribe();
        stream::unfold((changes, true), |(mut changes, first)| async move {
            if !first && changes.changed().await.is_err() {
                return None;
            }
            Some(((), (changes, false)))
        })
        .boxed()
    }

    pub async fn upsert(
        &self,
        input: ScheduledTaskUpsertInput,
    ) -> Result<ScheduledTask, ScheduledTaskError> {
        self.inner.upsert(input).await
    }

    pub async fn set_enabled(
        &self,
        id: &str,
        enabled: bool,
    ) -> Result<ScheduledTask, ScheduledTaskError> {
        self.inner.set_enabled(id, enabled).await
    }

    pub async fn delete(&self, id: &str) -> Result<(), ScheduledTaskError> {
        self.inner.delete(id).await
    }

    /// Deletes only tasks that still target this thread, with their webhook deliveries.
    pub async fn delete_for_thread(&self, thread_id: &str) -> Result<(), ScheduledTaskError> {
        self.inner.delete_for_thread(thread_id).await
    }

    /// Points tasks bound to these threads at the project the threads moved to.
    pub async fn move_thread_tasks(
        &self,
        thread_ids: &[String],
        project_id: &str,
    ) -> Result<(), ScheduledTaskError> {
        self.inner.move_thread_tasks(thread_ids, project_id).await
    }

    /// The dispatched thread, or `None` if dispatch failed; the task's binding stays.
    pub async fn run_now(&self, id: &str) -> Result<RunNowResult, ScheduledTaskError> {
        self.inner.run_now(id).await
    }

    pub async fn rotate_webhook_token(
        &self,
        id: &str,
    ) -> Result<ScheduledTask, ScheduledTaskError> {
        self.inner.rotate_webhook_token(id).await
    }

    /// `{ deliveries }` in its encoded form.
    pub async fn list_webhook_deliveries(
        &self,
        id: &str,
        accept_any_outcome: bool,
    ) -> Result<Value, ScheduledTaskError> {
        self.inner
            .list_webhook_deliveries(id, accept_any_outcome)
            .await
    }

    /// `{ delivery }` in its encoded form.
    pub async fn get_webhook_delivery(
        &self,
        id: &str,
        delivery_id: &str,
        accept_any_outcome: bool,
    ) -> Result<Value, ScheduledTaskError> {
        self.inner
            .get_webhook_delivery(id, delivery_id, accept_any_outcome)
            .await
    }

    /// Verifies, logs and dispatches; answers after logging while the run goes on.
    pub async fn trigger_webhook(
        &self,
        request: WebhookTriggerRequest,
    ) -> Result<WebhookTriggerResult, ScheduledTaskError> {
        self.inner.trigger_webhook(request).await
    }

    /// One tick of `scheduled-tasks`.
    pub async fn run_due_tasks(&self) -> Result<(), ScheduledTaskError> {
        self.inner.run_due_tasks().await
    }

    /// One tick of `webhook-coalescing`.
    pub async fn dispatch_pending_webhooks(&self) -> Result<(), ScheduledTaskError> {
        self.inner.dispatch_pending_webhooks().await
    }

    /// To call before the service is dropped: takes no more webhooks and lets the admissions and
    /// runs under way write their records.
    pub async fn close(&self) {
        self.scope.close().await;
    }

    /// Waits until the work the service started has ended.
    pub async fn settle(&self) {
        self.scope.settle().await;
    }
}

#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/139_AgentTaskList.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        // An agent's task list. Subtasks are rows pointing at a parent, so the tree is
        // a query rather than a nested payload, and a depth cap lives in the service.
        "
    CREATE TABLE IF NOT EXISTS agent_tasks (
      task_id TEXT PRIMARY KEY,
      project_id TEXT NOT NULL,
      title TEXT NOT NULL,
      description TEXT NOT NULL,
      status TEXT NOT NULL,
      priority TEXT NOT NULL,
      phase TEXT NOT NULL,
      sort_index INTEGER NOT NULL,
      parent_task_id TEXT,
      assigned_agent TEXT,
      thread_id TEXT,
      dependencies_json TEXT NOT NULL,
      artifacts_json TEXT NOT NULL,
      criteria_json TEXT NOT NULL,
      expected_output TEXT,
      blocked_reason TEXT,
      progress INTEGER,
      due_at TEXT,
      created_at TEXT NOT NULL,
      started_at TEXT,
      completed_at TEXT,
      updated_at TEXT NOT NULL,
      created_by_json TEXT NOT NULL,
      updated_by_json TEXT NOT NULL
    )
  ",
        // The board reads by project, the agent view by assignment, and the lifecycle
        // sorts on updated_at.
        "
    CREATE INDEX IF NOT EXISTS idx_agent_tasks_project
    ON agent_tasks(project_id, updated_at DESC)
  ",
        "
    CREATE INDEX IF NOT EXISTS idx_agent_tasks_agent
    ON agent_tasks(assigned_agent, updated_at DESC)
    WHERE assigned_agent IS NOT NULL
  ",
        // A delete has to find the subtree under a task before it can remove it.
        "
    CREATE INDEX IF NOT EXISTS idx_agent_tasks_parent
    ON agent_tasks(parent_task_id, sort_index)
    WHERE parent_task_id IS NOT NULL
  ",
        // Dependency checks ask "who is waiting on this", so the link needs an index too.
        "
    CREATE TABLE IF NOT EXISTS agent_task_dependencies (
      task_id TEXT NOT NULL,
      depends_on_task_id TEXT NOT NULL,
      PRIMARY KEY (task_id, depends_on_task_id)
    )
  ",
        "
    CREATE INDEX IF NOT EXISTS idx_agent_task_dependencies_depends_on
    ON agent_task_dependencies(depends_on_task_id, task_id)
  ",
        // One row per execution event. Kept separate so the list read stays bounded
        // and the detail read can page through history.
        "
    CREATE TABLE IF NOT EXISTS agent_task_updates (
      update_id TEXT PRIMARY KEY,
      task_id TEXT NOT NULL,
      at TEXT NOT NULL,
      actor_json TEXT NOT NULL,
      kind TEXT NOT NULL,
      message TEXT NOT NULL,
      status TEXT,
      progress INTEGER
    )
  ",
        "
    CREATE INDEX IF NOT EXISTS idx_agent_task_updates_task
    ON agent_task_updates(task_id, at DESC)
  ",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}

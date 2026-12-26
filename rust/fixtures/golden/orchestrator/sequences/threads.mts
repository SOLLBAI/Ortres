import type { Sequence } from "../recording.mts";
import {
  asked,
  claude,
  codex,
  create,
  ended,
  failed,
  finished,
  item,
  message,
  on,
  providerThread,
  queue,
  running,
  started,
  working,
} from "./helpers.mts";

const refused = { fails: "OrchestratorDispatchError" };
const key = { host: "github.com", repository: "owner/repository", number: 24 };
const url = "https://github.com/owner/repository/pull/24";
const linkPullRequest = (threadId: string, number: number, source: string, fields = {}) =>
  on(
    threadId,
    "thread.pull-request.link",
    {
      ...key,
      number,
      url: `https://github.com/owner/repository/pull/${number}`,
      source,
      ...fields,
    },
    `${number}:${source}`,
  );
const snapshot = {
  state: "open",
  title: "Watched pull request",
  headBranch: "feature",
  baseBranch: "main",
  isDraft: false,
  updatedAt: null,
  syncedAt: "2026-05-01T00:00:00.000Z",
  checksState: "pending",
};
const agentMessage = { createdBy: "agent", creationSource: "server" };
const notification = {
  source: { kind: "monitor" },
  outcome: "updated",
  summary: "Monitor updated",
};
const fork = (source: string, target: string, fields = {}) => ({
  type: "thread.fork",
  commandId: `fork:${source}:${target}`,
  createdBy: "user",
  creationSource: "web",
  sourceThreadId: source,
  targetThreadId: target,
  sourcePoint: { type: "latest_stable" },
  ...fields,
});
const mergeBack = (source: string, target: string, id = "", fields = {}) => ({
  ...fork(source, target, fields),
  type: "thread.merge_back",
  commandId: `merge:${source}:${target}${id}`,
});

export const threads: ReadonlyArray<Sequence> = [
  {
    name: "renames, moves and syncs a branch pull request",
    from: "runtimeLayer: applies lifecycle commands idempotently and emits archive/removal shell deltas",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      const moved = { title: "Renamed", branch: "feature/v2", worktreePath: "/work/tree" };
      yield* w.dispatch(on("a", "thread.metadata.update", moved));
      const stale = { branch: "stale", worktreePath: "/work/stale" };
      yield* w.dispatch(
        on("a", "thread.metadata.update", { ...stale, expectedWorktreePath: null }, "stale-path"),
        refused,
      );
      yield* w.dispatch(
        on("a", "thread.metadata.update", { ...stale, expectedBranch: "main" }, "stale-branch"),
        refused,
      );
      const branchPullRequest = { projectId: "p", ...key, host: undefined, url };
      const sync = (id: string, expected = {}, fields = {}) =>
        on(
          "a",
          "thread.pull-request.sync",
          {
            projectId: "p",
            snapshotSequence: 3,
            expected: {
              workspaceRoot: "/work/p",
              branch: "feature/v2",
              worktreePath: "/work/tree",
              linkedPullRequest: null,
              branchPullRequest: null,
              ...expected,
            },
            branchPullRequest,
            ...fields,
          },
          id,
        );
      yield* w.project("p", { workspaceRoot: "/work/moved" }, "project.meta-updated");
      yield* w.dispatch(sync("moved-project"), refused);
      yield* w.project("p", { workspaceRoot: "/work/p" }, "project.meta-updated");
      yield* w.dispatch(on("a", "thread.visit", { visitedAt: "2026-05-01T00:02:30.000Z" }));
      yield* w.dispatch(sync("branch"));
      yield* w.dispatch(sync("stale", {}, { branchPullRequest: null }), refused);
      yield* w.dispatch(
        sync("replaces", { branchPullRequest }, { linkedPullRequest: branchPullRequest }),
        refused,
      );
      yield* w.dispatch(
        sync(
          "replaces-now",
          { branchPullRequest },
          { linkedPullRequest: branchPullRequest, snapshotSequence: 20 },
        ),
      );
    },
  },
  {
    name: "sets modes, model, order and tags",
    from: "runtimeLayer: applies lifecycle commands idempotently and emits archive/removal shell deltas",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(on("a", "thread.runtime-mode.set", { runtimeMode: "approval-required" }));
      yield* w.dispatch(on("a", "thread.interaction-mode.set", { interactionMode: "plan" }));
      yield* w.dispatch(
        on("a", "thread.model-selection.set", { modelSelection: { ...codex, model: "gpt-5.5" } }),
      );
      yield* w.dispatch(on("a", "thread.active.reorder", { orderKey: "a0" }));
      for (const [id, tag, tagged] of [
        ["add", "demo", true],
        ["retry", "demo", true],
        ["other", "private", true],
        ["remove", "demo", false],
      ])
        yield* w.dispatch(on("a", "thread.tag.set", { tag, tagged }, String(id)));
    },
  },
  {
    name: "settles and unsettles",
    from: "runtimeLayer: applies lifecycle commands idempotently and emits archive/removal shell deltas",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      const auto = (id: string, snapshotAt: string) =>
        on("a", "thread.auto-settle", { snapshotAt }, id);
      yield* w.dispatch(auto("stale", "2026-05-01T00:00:00.999Z"), refused);
      yield* w.dispatch(auto("now", "2026-05-01T00:00:02.000Z"));
      yield* w.dispatch(on("a", "thread.settle", {}, "again"));
      yield* w.dispatch(on("a", "thread.active.reorder", { orderKey: "a0" }), refused);
      yield* w.dispatch(on("a", "thread.unsettle", { reason: "user" }));
      yield* w.dispatch(on("a", "thread.unsettle", { reason: "user" }, "again"));
      yield* w.dispatch(auto("overridden", "2026-05-01T01:00:00.000Z"), refused);
      yield* w.dispatch(
        on("a", "thread.settle", { settledAt: "2026-04-30T00:00:00.000Z" }, "dated"),
      );
      const restore = (restoreUnsettledAt: string | null, id: string) =>
        on("a", "thread.unsettle", { reason: "user", restoreUnsettledAt }, id);
      yield* w.dispatch(restore("2026-04-29T00:00:00.000Z", "restore"));
      yield* w.dispatch(on("a", "thread.settle", { expectedLatestRunId: "run:none" }, "raced"), {
        fails: "OrchestratorDispatchError",
      });
      yield* w.dispatch(on("a", "thread.settle", {}, "last"));
      yield* w.dispatch(restore(null, "restore-null"));
    },
  },
  {
    name: "pins, reorders and unpins",
    from: "runtimeLayer: applies lifecycle commands idempotently and emits archive/removal shell deltas",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(on("a", "thread.pin.reorder", { orderKey: "a1" }, "unpinned"), refused);
      yield* w.dispatch(on("a", "thread.settle"));
      yield* w.dispatch(on("a", "thread.pin", { orderKey: "a1" }));
      yield* w.dispatch(on("a", "thread.pin", { orderKey: "a2" }, "again"));
      yield* w.dispatch(on("a", "thread.pin.reorder", { orderKey: "a3" }));
      yield* w.dispatch(on("a", "thread.pin.reorder", { orderKey: "a3" }, "again"));
      yield* w.dispatch(on("a", "thread.active.reorder", { orderKey: "a0" }), refused);
      yield* w.dispatch(on("a", "thread.snooze", { snoozedUntil: "2026-05-02T00:00:00.000Z" }));
      yield* w.dispatch(on("a", "thread.pin", {}, "wakes"));
      yield* w.dispatch(on("a", "thread.settle", {}, "pinned"));
      yield* w.dispatch(on("a", "thread.unpin"));
    },
  },
  {
    name: "snoozes and wakes",
    from: "Orchestrator.control-reads: explicit settle clears snooze atomically and stays idempotent after re-snoozing",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      const snooze = (snoozedUntil: string, id: string) =>
        on("a", "thread.snooze", { snoozedUntil }, id);
      yield* w.dispatch(snooze("2026-04-30T00:00:00.000Z", "past"), refused);
      yield* w.dispatch(on("a", "thread.settle"));
      yield* w.dispatch(snooze("2026-05-02T00:00:00.000Z", "settled"));
      yield* w.dispatch(on("a", "thread.settle", {}, "clears"));
      yield* w.dispatch(on("a", "thread.settle", {}, "clears"));
      yield* w.dispatch(snooze("2026-05-02T00:00:00.000Z", "again"));
      yield* w.dispatch(on("a", "thread.unsnooze", { reason: "user" }));
      yield* w.dispatch(on("a", "thread.unsnooze", { reason: "user" }, "awake"));
      yield* w.dispatch(on("a", "thread.auto-settle.set", { enabled: false }));
      yield* w.dispatch(on("a", "thread.auto-settle.set", { enabled: false }, "again"));
      yield* w.dispatch(on("a", "thread.auto-settle.set", { enabled: true }, "on"));
    },
  },
  {
    name: "refuses changes of an archived thread",
    from: "runtimeLayer: applies lifecycle commands idempotently and emits archive/removal shell deltas",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(on("a", "thread.unarchive", {}, "active"), refused);
      yield* w.dispatch(on("a", "thread.archive"));
      yield* w.dispatch(on("a", "thread.archive", {}, "again"), refused);
      yield* w.dispatch(on("a", "thread.settle"), refused);
      yield* w.dispatch(on("a", "thread.pin"), refused);
      yield* w.dispatch(message("a", "archived"));
      yield* w.dispatch(on("a", "thread.unarchive"));
      yield* w.dispatch(on("a", "thread.delete", { deleteProviderHistory: true }));
      yield* w.dispatch(message("a", "deleted"));
    },
  },
  {
    name: "marks a finished thread unread",
    from: "Orchestrator.control-reads: mark unread retires an expired snooze so a dismissed wake stays dismissed",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(on("a", "thread.mark-unread", {}, "never-ran"), refused);
      yield* w.dispatch(message("a", "1"));
      yield* running(w, "a");
      yield* ended(w, "a");
      yield* w.dispatch(on("a", "thread.visit", { visitedAt: "2026-05-01T00:01:00.000Z" }));
      yield* w.dispatch(on("a", "thread.mark-unread"));
      yield* w.dispatch(on("a", "thread.snooze", { snoozedUntil: "2026-05-01T01:00:00.000Z" }));
      yield* w.dispatch(on("a", "thread.mark-unread", {}, "snoozed"));
      w.advance(3_600_000);
      yield* w.dispatch(on("a", "thread.mark-unread", {}, "expired"));
    },
  },
  {
    name: "links pull requests and issues",
    from: "runtimeLayer: retains multiple pull requests and dismissed stack members through rebuilds",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(linkPullRequest("a", 1, "manual", { host: "GitHub.com" }));
      yield* w.dispatch(linkPullRequest("a", 2, "stack", { repository: "Owner/Repository" }));
      yield* w.dispatch(linkPullRequest("a", 2, "agent"));
      const unlink = (number: number, id = "") =>
        on("a", "thread.pull-request.unlink", { ...key, number }, `${number}${id}`);
      yield* w.dispatch(unlink(2));
      yield* w.dispatch(unlink(1));
      yield* w.dispatch(unlink(1, ":again"));
      yield* w.dispatch({ ...linkPullRequest("a", 2, "stack"), commandId: "rediscovered" });
      yield* w.dispatch(
        linkPullRequest("a", 2, "manual", {
          repositoryWebUrl: "https://github.com/owner/repository",
        }),
      );
      const issue = { tracker: "github", host: "GitHub.com", scope: "owner/repository", key: "7" };
      const linked = {
        ...issue,
        projectId: "p",
        url: "https://github.com/owner/repository/issues/7",
        displayKey: "#7",
        title: "An issue",
        source: "manual",
      };
      yield* w.dispatch(on("a", "thread.issue.link", linked));
      yield* w.dispatch(on("a", "thread.issue.link", { ...linked, title: "Again" }, "again"));
      yield* w.dispatch(on("a", "thread.issue.unlink", issue));
      yield* w.dispatch(on("a", "thread.issue.unlink", issue, "again"));
    },
  },
  {
    name: "keeps the branch pull request when linking another",
    from: "runtimeLayer: keeps the branch pull request when linking another pull request",
    *run(w) {
      yield* w.project("p");
      const sync = (threadId: string) =>
        on(threadId, "thread.pull-request.sync", {
          projectId: "p",
          snapshotSequence: 0,
          expected: {
            workspaceRoot: "/work/p",
            branch: "feature",
            worktreePath: null,
            linkedPullRequest: null,
            branchPullRequest: null,
          },
          branchPullRequest: { projectId: "p", repository: key.repository, number: 24, url },
        });
      const other = { repository: "owner/other", url: "https://github.com/owner/other/pull/3" };
      for (const [threadId, source, fields] of [
        ["manual", "manual", {}],
        ["created", "created", {}],
        ["elsewhere", "created", other],
        ["agent", "agent", other],
      ] as const) {
        yield* w.dispatch(create(threadId, { branch: "feature" }));
        yield* w.dispatch(sync(threadId));
        yield* w.dispatch(linkPullRequest(threadId, 3, source, fields));
      }
      const linkedPullRequest = { projectId: "p", repository: key.repository, number: 9, url };
      yield* w.dispatch(on("manual", "thread.metadata.update", { linkedPullRequest }, "link"));
      yield* w.dispatch(
        on("manual", "thread.metadata.update", { linkedPullRequest: null }, "unlink"),
      );
    },
  },
  {
    name: "starts, records and stops a pull request watch",
    from: "runtimeLayer: starts, records, and stops a pull request watch",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      const watching = (id: string, fields = {}) =>
        on("a", "thread.pull-request.watch", { ...key, watching: true, ...fields }, id);
      yield* w.dispatch(watching("unlinked"));
      yield* w.dispatch(watching("start", { link: { url, source: "agent" }, until: "merged" }));
      const { thread } = yield* w.projection("a");
      const { watch } = thread.pullRequests[0];
      const recorded = { ...watch, headSha: "abc123", failedChecks: ["lint"], wakes: 1 };
      const sync = (id: string, fields: object) =>
        on(
          "a",
          "thread.pull-request-watch.sync",
          { ...key, startedAt: watch.startedAt, ...fields },
          id,
        );
      yield* w.dispatch(sync("record", { watch: { ...recorded, checksPending: true } }));
      yield* w.dispatch(on("a", "thread.pull-request-watch.checks-reopen"));
      yield* w.dispatch(on("a", "thread.pull-request-watch.checks-reopen", {}, "nothing"));
      yield* w.dispatch(watching("stop", { watching: false }));
      const wake = {
        messageId: "message:late",
        text: "Update",
        notification: { ...notification, summary: "#24" },
      };
      yield* w.dispatch(sync("late", { watch: { ...recorded, wakes: 2 }, wake }), refused);
      yield* w.dispatch(
        on("a", "thread.pull-request-link.sync", { ...key, snapshot, stack: null }),
      );
      yield* w.dispatch(watching("again"));
      yield* w.dispatch(watching("until-checks", { until: "checks", checksPending: false }));
      yield* w.dispatch(on("a", "thread.settle"));
      yield* w.dispatch(watching("settled"), refused);
      yield* w.dispatch(on("a", "thread.archive"));
      yield* w.dispatch(watching("archived"), refused);
    },
  },
  {
    name: "a watch wakes its thread",
    from: "runtimeLayer: wakes once when a watched pull request merges, naming the merge commit",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      const watch = { ...key, watching: true, link: { url, source: "agent" } };
      yield* w.dispatch(on("a", "thread.pull-request.watch", watch));
      const { thread } = yield* w.projection("a");
      const started = thread.pullRequests[0].watch;
      const sync = (id: string, fields: object) =>
        on(
          "a",
          "thread.pull-request-watch.sync",
          { ...key, startedAt: started.startedAt, ...fields },
          id,
        );
      const wake = (id: string) => ({
        messageId: `message:${id}`,
        text: `Text of ${id}`,
        notification: { ...notification, summary: id },
      });
      yield* w.dispatch(
        sync("fails", { watch: { ...started, headSha: "abc" }, wake: wake("fails") }),
      );
      yield* w.dispatch(sync("merged", { watch: null, wake: wake("merged") }));
    },
  },
  {
    name: "updates title, profile and limit recovery",
    from: "runtimeLayer: limit recovery",
    *run(w) {
      yield* started(w, "a");
      const update = (id: string, fields: object) => on("a", "thread.metadata.update", fields, id);
      yield* w.dispatch(update("profile", { agentProfileId: "reviewer" }));
      yield* w.dispatch(update("no-profile", { agentProfileId: null }));
      yield* w.dispatch(update("regenerate", { regenerateTitle: true }));
      const complete = (id: string, fields: object) =>
        on("a", "thread.title.regeneration.complete", fields, id);
      yield* w.dispatch(complete("other", { requestId: "another", title: "Late" }));
      yield* w.dispatch(
        complete("done", {
          requestId: "thread.metadata.update:a:regenerate",
          title: "Generated",
          outcome: { status: "renamed" },
        }),
      );
      const recovery = { runId: "run:thread:a:ordinal:1", resetAt: "2026-05-01T05:00:00.000Z" };
      yield* w.dispatch(update("too-early", { limitRecovery: { ...recovery, snooze: true } }), {
        fails: "OrchestratorDispatchError",
      });
      yield* running(w, "a");
      yield* failed(w, "a", 1, { resetAt: recovery.resetAt });
      yield* w.dispatch(update("resume", { limitRecovery: { ...recovery, autoResume: true } }));
      yield* w.dispatch(update("snooze", { limitRecovery: { ...recovery, snooze: true } }));
      yield* w.dispatch(update("both-off", { limitRecovery: null }));
      yield* w.dispatch(update("armed", { limitRecovery: { ...recovery, autoResume: true } }));
      yield* w.dispatch(on("a", "thread.settle"));
      yield* w.dispatch(
        update("settled", { limitRecovery: { ...recovery, autoResume: true } }),
        refused,
      );
    },
  },
  {
    name: "changes the workspace and mode of a live session",
    from: "Orchestrator.control-reads: dispatches metadata, queue resume and request controls without hydrating unrelated history",
    *run(w) {
      const run = yield* working(w, "a", { modelSelection: claude });
      const { providerThreads } = yield* w.projection("a");
      const { id, providerSessionId } = providerThreads[0];
      const live = { instanceId: "claude" };
      yield* w.session(providerSessionId, { ...live, appliesModelSelection: true });
      const model = (name: string) =>
        on("a", "thread.model-selection.set", { modelSelection: { ...claude, model: name } }, name);
      yield* w.dispatch(model("claude-opus-5"));
      yield* w.dispatch(on("a", "thread.model-selection.set", { modelSelection: codex }, "busy"), {
        fails: "OrchestratorProviderSelectionBusyError",
      });
      yield* w.dispatch(model("restart-model"), {
        fails: "OrchestratorProviderSelectionBusyError",
      });
      yield* ended(w, "a", run.ordinal);
      yield* w.session(providerSessionId, { ...live, backgroundWork: [id] });
      const move = (id: string) =>
        on("a", "thread.metadata.update", { worktreePath: "/work/tree" }, id);
      yield* w.dispatch(move("busy"), refused);
      yield* w.session(providerSessionId, live);
      yield* w.dispatch(move("idle"));
      yield* w.dispatch(on("a", "thread.runtime-mode.set", { runtimeMode: "approval-required" }));
    },
  },
  {
    name: "switches providers",
    from: "Orchestrator.control-reads: dispatches metadata, queue resume and request controls without hydrating unrelated history",
    *run(w) {
      yield* finished(w, "a");
      const select = (instanceId: string, model: string, type = "thread.model-selection.set") =>
        on("a", type, { modelSelection: { instanceId, model } }, `${instanceId}:${model}`);
      yield* w.dispatch(select("missing", "model"), { fails: "OrchestratorProviderAdapterError" });
      yield* w.dispatch(select("codex", "restart-model"));
      yield* w.dispatch(select("claude", claude.model));
      yield* w.dispatch(select("codex", "gpt-5.5", "provider.switch"));
      yield* w.dispatch(select("codex_alternate", "gpt-5.5", "provider.switch"));
    },
  },
  {
    name: "detaches a provider session",
    from: "Orchestrator.control-reads: dispatches metadata, queue resume and request controls without hydrating unrelated history",
    *run(w) {
      yield* finished(w, "a");
      const { providerSessions } = yield* w.projection("a");
      const detach = (providerSessionId: string, id: string, fields = {}) =>
        on("a", "provider-session.detach", { providerSessionId, ...fields }, id);
      yield* w.dispatch(detach("missing", "missing"), refused);
      yield* w.dispatch(detach(providerSessions[0].id, "reason", { reason: "Signed out." }));
      yield* w.dispatch(detach(providerSessions[0].id, "again"), refused);
    },
  },
  {
    name: "settles and archives a thread with a live session",
    from: "runtimeLayer: cancels preparing work on archive and keeps it cancelled through replay",
    *run(w) {
      yield* finished(w, "a");
      yield* w.dispatch(on("a", "thread.settle"));
      yield* w.dispatch(create("b"));
      yield* w.dispatch(
        message("b", "b-1", {
          dispatchMode: {
            type: "defer_start",
            workspaceStrategy: { type: "worktree", baseRef: "main" },
          },
        }),
      );
      yield* w.dispatch(queue("b", "b-2"));
      yield* w.dispatch(on("b", "thread.archive"));
    },
  },
  {
    name: "settling answers questions and drops automatic messages",
    from: "runtimeLayer: settles past held automatic messages but preserves a held user queue",
    *run(w) {
      yield* finished(w, "a");
      yield* asked(w, "a");
      yield* w.dispatch(on("a", "thread.settle", {}, "question"));
      yield* w.dispatch(create("b"));
      yield* asked(w, "b", null, {
        kind: "command",
        responds: { type: "not_resumable", reason: "Asked by a hook." },
      });
      yield* w.dispatch(on("b", "thread.settle"), refused);
      yield* w.dispatch(on("b", "thread.snooze", { snoozedUntil: "2026-05-02T00:00:00.000Z" }), {
        fails: "OrchestratorDispatchError",
      });
      yield* w.dispatch(create("c"));
      yield* w.dispatch(message("c", "c-1"));
      yield* running(w, "c");
      yield* w.dispatch(queue("c", "c-wake", { ...agentMessage, notification }));
      yield* w.dispatch(queue("c", "c-user"));
      yield* w.dispatch(on("c", "thread.snooze", { snoozedUntil: "2026-05-02T00:00:00.000Z" }), {
        fails: "OrchestratorDispatchError",
      });
      yield* failed(w, "c", 1, { class: "provider_error", code: "error" });
      yield* w.dispatch(on("c", "thread.settle", {}, "user-queue"), refused);
      const { runs } = yield* w.projection("c");
      yield* w.dispatch(on("c", "queued-run.cancel", { runId: runs[2].id }));
      yield* w.dispatch(on("c", "thread.settle", {}, "automatic"));
    },
  },
  {
    name: "automatic settlement waits for a queued wake",
    from: "runtimeLayer: automatic settlement refuses a held wake only within the queued-turn grace",
    *run(w) {
      const active = yield* working(w, "a");
      yield* w.dispatch(queue("a", "wake", { ...agentMessage, notification }));
      const wake = yield* w.run("a", 2);
      const event = { type: "run.updated", threadId: "a" };
      yield* w.write(
        [
          { ...event, payload: { ...active, status: "completed", completedAt: w.now() } },
          { ...event, payload: { ...wake, queueHeld: true } },
        ],
        "command:runtime-reconcile:held-wake",
      );
      const { thread } = yield* w.projection("a");
      const settle = (id: string) =>
        on("a", "thread.auto-settle", { snapshotAt: thread.updatedAt }, id);
      yield* w.dispatch(settle("early"), refused);
      w.advance(120_000);
      yield* w.dispatch(settle("late"));
    },
  },
  {
    name: "settling waits for work in the background",
    from: "Orchestrator.ts: thread.settle",
    *run(w) {
      yield* finished(w, "a");
      yield* item(w, "a", 1, "command_execution", {
        status: "running",
        completedAt: null,
        input: "sleep 100",
      });
      yield* w.dispatch(on("a", "thread.settle", {}, "command"));
      yield* w.dispatch(on("a", "thread.unsettle", { reason: "user" }));
      const pendingBackgroundTasks = [{ taskId: "task", kind: "background_task" }];
      yield* providerThread(w, "a", 1, { pendingBackgroundTasks });
      yield* w.dispatch(on("a", "thread.settle", {}, "task"), refused);
    },
  },
  {
    name: "deletes a thread with its side chats",
    from: "ThreadFork.execution: closing a side chat deletes it only while unused; a deleted parent takes no more",
    *run(w) {
      yield* finished(w, "a");
      yield* w.dispatch(fork("a", "side", { sideChat: true }));
      yield* w.dispatch(fork("a", "used", { sideChat: true, title: "Used side chat" }));
      yield* w.dispatch(message("used", "used-1"));
      yield* w.dispatch(on("used", "thread.delete", { onlyIfUnused: true }));
      yield* w.dispatch(on("side", "thread.delete", { onlyIfUnused: true }));
      yield* w.dispatch(on("a", "thread.delete"));
      yield* w.dispatch(fork("a", "late", { sideChat: true }), refused);
      yield* w.dispatch(on("missing", "thread.delete"), { fails: "OrchestratorProjectionError" });
    },
  },
  {
    name: "archives and brings back side chats",
    from: "ThreadFork.execution: archiving a parent stops and archives its side chats; unarchiving brings them back",
    *run(w) {
      yield* finished(w, "a");
      yield* w.dispatch(fork("a", "one", { sideChat: true }));
      yield* w.dispatch(fork("a", "two", { sideChat: true }));
      yield* w.dispatch(on("one", "thread.archive"));
      yield* w.dispatch(on("a", "thread.archive"));
      yield* w.dispatch(on("a", "thread.unarchive"));
    },
  },
  {
    name: "forks a thread and merges back",
    from: "runtimeLayer: refuses busy merge-back targets without blocking the queue",
    *run(w) {
      yield* started(w, "a");
      yield* w.dispatch(fork("a", "early"), refused);
      yield* w.dispatch(fork("a", "digest", { sideChat: true }));
      yield* running(w, "a");
      yield* ended(w, "a");
      yield* w.dispatch(fork("a", "b"));
      yield* w.dispatch(
        { ...fork("a", "b"), commandId: "fork:again" },
        {
          fails: "OrchestratorThreadAlreadyExistsError",
        },
      );
      const run = yield* w.run("a");
      yield* w.dispatch(
        fork("a", "c", { sourcePoint: { type: "run", runId: run.id }, title: "C" }),
      );
      yield* w.dispatch(mergeBack("b", "a", ":nothing-ran"), refused);
      yield* w.dispatch(message("b", "b-1"));
      yield* running(w, "b");
      yield* w.dispatch(mergeBack("b", "a", ":running"), refused);
      yield* ended(w, "b");
      yield* w.dispatch(mergeBack("a", "b"), refused);
      yield* w.dispatch(mergeBack("b", "a"));
      yield* w.dispatch(mergeBack("b", "a", ":again"));
      yield* w.dispatch(message("c", "c-1"));
      yield* running(w, "c");
      yield* ended(w, "c");
      yield* w.dispatch(mergeBack("c", "a"), refused);
      yield* w.dispatch(message("a", "a-2"));
    },
  },
  {
    name: "a side chat waits for its parent's worktree",
    from: "ThreadFork.execution: a side chat waits for the parent's new worktree, also after its setup ended",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      yield* w.dispatch(
        message("a", "1", {
          dispatchMode: {
            type: "defer_start",
            workspaceStrategy: { type: "worktree", baseRef: "main", branch: "feature" },
          },
        }),
      );
      yield* w.dispatch(fork("a", "side", { sideChat: true }), refused);
    },
  },
  {
    name: "moves a folder's thread into a project",
    from: "runtimeLayer: moves a thread into a project rooted at its own folder",
    *run(w) {
      yield* w.project("p");
      yield* w.project("own", { workspaceRoot: "/work/tree" });
      yield* w.dispatch(create("a", { worktreePath: "/work/tree" }));
      const adopt = (projectId: string, id = projectId) =>
        on("a", "thread.project.adopt-folder", { projectId }, id);
      yield* w.dispatch(adopt("missing"), refused);
      yield* w.dispatch(adopt("p"), refused);
      yield* w.dispatch(adopt("own"));
      yield* w.dispatch(message("a", "1"));
      yield* w.dispatch(adopt("own", "busy"), refused);
    },
  },
  {
    name: "shares a thread with a guest",
    from: "GuestShare: redeems a guest link once and sends each guest message once, with its turn",
    *run(w) {
      yield* w.project("p");
      yield* w.dispatch(create("a"));
      const share = (type: string, id: string, fields = {}) =>
        on("a", `thread.${type}`, { shareId: "share:one", ...fields }, id);
      const open = { host: "env.t3.test", expiresAt: "2026-05-02T00:00:00.000Z" };
      const guest = { guestMessageId: "guest-message:one" };
      yield* w.dispatch(share("guest-share.open", "open", open));
      const text = "Why not keep the old cache?";
      yield* w.dispatch(share("guest-message.submit", "early", { ...guest, text }), refused);
      yield* w.dispatch(share("guest-share.redeem", "redeem", { guestName: "Sam" }));
      yield* w.dispatch(share("guest-share.redeem", "again", { guestName: "Sam" }), refused);
      yield* w.dispatch(on("a", "thread.settle"));
      yield* w.dispatch(share("guest-message.submit", "submit", { ...guest, text }));
      yield* w.dispatch(
        share("guest-share.open", "replace", { ...open, shareId: "share:two" }),
        refused,
      );
      yield* w.dispatch(message("a", "sent", { ...guest, text: "ignored" }));
      yield* w.dispatch(message("a", "sent-again", { ...guest, text: "ignored" }), refused);
      const other = { guestMessageId: "guest-message:two" };
      yield* w.dispatch(share("guest-message.submit", "two", { ...other, text: "Dismiss me" }));
      yield* w.dispatch(on("a", "thread.guest-message.dismiss", other));
      yield* w.dispatch(on("a", "thread.guest-share.close"));
      yield* w.dispatch(create("b"));
      const context = { version: 1, records: [], guest: { ...guest, name: "Sam", text: "Mine" } };
      yield* w.dispatch(message("b", "own", { context }));
    },
  },
  {
    name: "keeps and dismisses a queued guest message",
    from: "GuestShare: shows a guest message as dismissed when the owner cancels its queued send",
    *run(w) {
      yield* started(w, "a");
      const share = { shareId: "share:one" };
      const guest = { guestMessageId: "guest-message:one" };
      const open = { ...share, host: "env.t3.test", expiresAt: "2026-05-02T00:00:00.000Z" };
      yield* w.dispatch(on("a", "thread.guest-share.open", open));
      yield* w.dispatch(on("a", "thread.guest-share.redeem", { ...share, guestName: "Sam" }));
      yield* w.dispatch(
        on("a", "thread.guest-message.submit", { ...share, ...guest, text: "Why?" }),
      );
      yield* w.dispatch(queue("a", "guest", guest));
      const { id: runId } = yield* w.run("a", 2);
      yield* w.dispatch(on("a", "queued-run.edit", { runId, text: "Edited" }), {
        fails: "OrchestratorCommandRejectedError",
      });
      yield* w.dispatch(on("a", "queued-run.cancel", { runId }));
    },
  },
];

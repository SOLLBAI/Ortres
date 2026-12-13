// @effect-diagnostics nodeBuiltinImport:off - builds a file database to race two clients.
import { assert, it } from "@effect/vitest";
import { ProjectId, TaskError, TaskId, TASK_LIST_MAX_LIMIT } from "@ortres/contracts";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeSqliteClient from "@ortres/shared/nodeSqliteClient";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Deferred from "effect/Deferred";
import * as Ref from "effect/Ref";
import * as Stream from "effect/Stream";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

import { runMigrations } from "../persistence/Migrations.ts";
import * as TaskService from "./TaskService.ts";

const layer = TaskService.layer.pipe(
  Layer.provideMerge(
    Layer.mergeAll(NodeSqliteClient.layer({ filename: ":memory:" }), NodeCrypto.layer),
  ),
);

const projectId = ProjectId.make("project-1");

/** Two clients on one file, so their claims genuinely run on separate connections. */
const fileLayer = (filename: string) =>
  TaskService.layer.pipe(
    Layer.provideMerge(
      Layer.mergeAll(
        NodeSqliteClient.layer({ filename, readerWorker: false, writerWorker: true }),
        NodeCrypto.layer,
      ),
    ),
  );

const claimWith = (filename: string, teamId: string) =>
  Effect.gen(function* () {
    const tasks = yield* TaskService.TaskService;
    return yield* tasks.claim({
      id: TaskId.make("raced-backlog"),
      teamId,
      actor: { type: "agent" },
    });
  }).pipe(Effect.provide(fileLayer(filename)));

it.effect("only one of two concurrent claims on separate connections wins", () => {
  const directory = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-task-claim-"));
  const filename = NodePath.join(directory, "tasks.sqlite");
  return Effect.gen(function* () {
    // WAL lets both claims read the empty team_id while the first holds its write.
    const setup = new NodeSqlite.DatabaseSync(filename);
    setup.exec("PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;");
    setup.close();

    yield* Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;
      yield* tasks.create({
        id: TaskId.make("raced-backlog"),
        projectId,
        title: "Race across connections",
      });
    }).pipe(Effect.provide(fileLayer(filename)));

    const claims = yield* Effect.all(
      [Effect.exit(claimWith(filename, "team-a")), Effect.exit(claimWith(filename, "team-b"))],
      { concurrency: 2 },
    );
    assert.strictEqual(claims.filter(Exit.isSuccess).length, 1);
    const winner = Exit.isSuccess(claims[0]!) ? "team-a" : "team-b";

    const detail = yield* Effect.gen(function* () {
      const tasks = yield* TaskService.TaskService;
      return yield* tasks.detail({ id: TaskId.make("raced-backlog") });
    }).pipe(Effect.provide(fileLayer(filename)));
    assert.strictEqual(detail.task.teamId, winner);

    const loser = claims.find(Exit.isFailure);
    if (loser !== undefined && Exit.isFailure(loser)) {
      const error = Cause.squash(loser.cause);
      assert.instanceOf(error, TaskError);
      assert.match(error.message, /another team/);
    }
  }).pipe(
    Effect.ensuring(Effect.sync(() => NodeFS.rmSync(directory, { recursive: true, force: true }))),
  );
});

it.layer(layer)("TaskService parent links", (it) => {
  it.effect("rolls parts up, enforces one team, and confirms a backlog item", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;

      const parent = yield* tasks.create({
        id: TaskId.make("backlog"),
        projectId,
        title: "Ship the backlog",
        requiresConfirmation: true,
      });
      assert.strictEqual(parent.task.status, "todo");

      const claimed = yield* tasks.claim({
        id: parent.task.id,
        teamId: "team-a",
        actor: { type: "agent" },
      });
      assert.strictEqual(claimed.task.teamId, "team-a");

      const rival = yield* Effect.exit(
        tasks.claim({ id: parent.task.id, teamId: "team-b", actor: { type: "agent" } }),
      );
      assert.isTrue(Exit.isFailure(rival));
      if (Exit.isFailure(rival)) {
        const error = Cause.squash(rival.cause);
        assert.instanceOf(error, TaskError);
        assert.match(error.message, /another team/);
      }

      yield* tasks.create({
        id: TaskId.make("part-1"),
        projectId,
        title: "Part one",
        parentTaskId: parent.task.id,
      });

      const early = yield* Effect.exit(tasks.confirm({ id: parent.task.id }));
      assert.isTrue(Exit.isFailure(early));
      if (Exit.isFailure(early)) {
        const error = Cause.squash(early.cause);
        assert.instanceOf(error, TaskError);
        assert.match(error.message, /Every part/);
      }

      yield* tasks.setStatus({
        id: TaskId.make("part-1"),
        status: "done",
        actor: { type: "agent" },
      });

      const waiting = yield* tasks.detail({ id: parent.task.id });
      assert.deepStrictEqual(waiting.task.rollup, {
        partsTotal: 1,
        partsDone: 1,
        needsDecision: false,
        awaitingConfirmation: true,
      });

      const confirmed = yield* tasks.confirm({ id: parent.task.id });
      assert.strictEqual(confirmed.task.status, "done");
      assert.isDefined(confirmed.task.confirmedAt);
    }),
  );

  it.effect("an agent moves its own part but cannot confirm a backlog item", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;
      const agent = { type: "agent", id: "thread:worker" } as const;

      const part = yield* tasks.create({
        projectId,
        title: "Agent's own part",
        assignedAgent: "backend",
      });
      const started = yield* tasks.setStatus({
        id: part.task.id,
        status: "in_progress",
        actor: agent,
      });
      assert.strictEqual(started.task.status, "in_progress");
      assert.deepStrictEqual(started.task.updatedBy, agent);

      const backlog = yield* tasks.create({
        id: TaskId.make("agent-backlog"),
        projectId,
        title: "Needs the user",
        requiresConfirmation: true,
      });
      yield* tasks.create({
        id: TaskId.make("agent-backlog-part"),
        projectId,
        title: "Finish it",
        parentTaskId: backlog.task.id,
      });
      yield* tasks.setStatus({
        id: TaskId.make("agent-backlog-part"),
        status: "done",
        actor: agent,
      });

      const refusal = yield* Effect.flip(tasks.confirm({ id: backlog.task.id, actor: agent }));
      assert.instanceOf(refusal, TaskError);
      assert.strictEqual(refusal.message, "Only the user can confirm a backlog item.");

      const waiting = yield* tasks.detail({ id: backlog.task.id });
      assert.strictEqual(waiting.task.status, "todo");
      assert.strictEqual(waiting.task.rollup?.awaitingConfirmation, true);

      const confirmed = yield* tasks.confirm({ id: backlog.task.id });
      assert.strictEqual(confirmed.task.status, "done");
    }),
  );

  it.effect("a reopened backlog item waits for confirmation again", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;

      const parent = yield* tasks.create({
        id: TaskId.make("backlog-reopen"),
        projectId,
        title: "Reopen the backlog",
        requiresConfirmation: true,
      });
      yield* tasks.create({
        id: TaskId.make("part-reopen"),
        projectId,
        title: "Part to finish",
        parentTaskId: parent.task.id,
      });
      yield* tasks.setStatus({
        id: TaskId.make("part-reopen"),
        status: "done",
        actor: { type: "agent" },
      });
      const confirmed = yield* tasks.confirm({ id: parent.task.id });
      assert.strictEqual(confirmed.task.status, "done");
      assert.isDefined(confirmed.task.confirmedAt);

      const reopened = yield* tasks.setStatus({
        id: parent.task.id,
        status: "todo",
        actor: { type: "user" },
      });
      assert.strictEqual(reopened.task.status, "todo");
      assert.isUndefined(reopened.task.confirmedAt);
      assert.strictEqual(reopened.task.rollup?.awaitingConfirmation, true);

      const premature = yield* Effect.exit(
        tasks.setStatus({
          id: parent.task.id,
          status: "done",
          actor: { type: "agent" },
        }),
      );
      assert.isTrue(Exit.isFailure(premature));
      if (Exit.isFailure(premature)) {
        const error = Cause.squash(premature.cause);
        assert.instanceOf(error, TaskError);
        assert.match(error.message, /waiting for the user to confirm/);
      }

      const reconfirmed = yield* tasks.confirm({ id: parent.task.id });
      assert.strictEqual(reconfirmed.task.status, "done");
      assert.isDefined(reconfirmed.task.confirmedAt);
    }),
  );

  it.effect("a refusal fails with its TaskError instead of a defect", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;
      const part = yield* tasks.create({ projectId, title: "Blocked without a reason" });

      const error = yield* Effect.flip(
        tasks.setStatus({ id: part.task.id, status: "blocked", actor: { type: "agent" } }),
      );
      assert.instanceOf(error, TaskError);
      assert.strictEqual(error.message, "A blocked task needs a reason.");
    }),
  );

  it.effect("refuses a parent task from another project", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;

      const parent = yield* tasks.create({
        id: TaskId.make("foreign-parent"),
        projectId,
        title: "Parent in project one",
      });

      const error = yield* Effect.flip(
        tasks.create({
          projectId: ProjectId.make("project-2"),
          title: "Part in project two",
          parentTaskId: parent.task.id,
        }),
      );
      assert.instanceOf(error, TaskError);
      assert.match(error.message, /another project/);
    }),
  );

  it.effect("a created task enters its starting status through the lifecycle rules", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;

      const userFailed = yield* Effect.flip(
        tasks.create({
          projectId,
          title: "A person cannot mark work failed",
          status: "failed",
          actor: { type: "user" },
        }),
      );
      assert.instanceOf(userFailed, TaskError);
      assert.match(userFailed.message, /Only the agent working the task/);

      const userInProgress = yield* tasks.create({
        projectId,
        title: "Started by its person",
        status: "in_progress",
        actor: { type: "user" },
      });
      assert.strictEqual(userInProgress.task.status, "in_progress");
      assert.isDefined(userInProgress.task.startedAt);

      const blocked = yield* Effect.flip(
        tasks.create({
          projectId,
          title: "Blocked without a reason",
          status: "blocked",
          actor: { type: "agent" },
        }),
      );
      assert.instanceOf(blocked, TaskError);
      assert.strictEqual(blocked.message, "A blocked task needs a reason.");

      const awaitingConfirmation = yield* Effect.flip(
        tasks.create({
          projectId,
          title: "Done but unconfirmed",
          status: "done",
          requiresConfirmation: true,
          actor: { type: "agent" },
        }),
      );
      assert.instanceOf(awaitingConfirmation, TaskError);
      assert.match(awaitingConfirmation.message, /waiting for the user to confirm/);

      const inProgress = yield* tasks.create({
        projectId,
        title: "Started by its agent",
        status: "in_progress",
        actor: { type: "agent" },
      });
      assert.strictEqual(inProgress.task.status, "in_progress");
      assert.isDefined(inProgress.task.startedAt);

      const done = yield* tasks.create({
        projectId,
        title: "Finished by its agent",
        status: "done",
        actor: { type: "agent" },
      });
      assert.strictEqual(done.task.status, "done");
      assert.isDefined(done.task.completedAt);
      assert.strictEqual(done.task.progress, 100);

      const userDone = yield* tasks.create({
        projectId,
        title: "Finished by its person",
        status: "done",
        actor: { type: "user" },
      });
      assert.strictEqual(userDone.task.status, "done");
      assert.isDefined(userDone.task.completedAt);
      assert.strictEqual(userDone.task.progress, 100);
    }),
  );

  it.effect("the user moves a task between board columns by hand", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;
      const created = yield* tasks.create({ projectId, title: "Move me by hand" });

      const started = yield* tasks.setStatus({
        id: created.task.id,
        status: "in_progress",
        actor: { type: "user" },
      });
      assert.strictEqual(started.task.status, "in_progress");
      assert.isDefined(started.task.startedAt);

      const failed = yield* Effect.flip(
        tasks.setStatus({
          id: created.task.id,
          status: "failed",
          actor: { type: "user" },
        }),
      );
      assert.instanceOf(failed, TaskError);
      assert.match(failed.message, /Only the agent working the task/);

      const reviewed = yield* tasks.setStatus({
        id: created.task.id,
        status: "in_review",
        actor: { type: "user" },
      });
      assert.strictEqual(reviewed.task.status, "in_review");

      const done = yield* tasks.setStatus({
        id: created.task.id,
        status: "done",
        actor: { type: "user" },
      });
      assert.strictEqual(done.task.status, "done");
      assert.isDefined(done.task.completedAt);
      assert.strictEqual(done.task.progress, 100);
    }),
  );

  it.effect("the user cannot mark a parent with unfinished parts done", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;
      const parent = yield* tasks.create({
        id: TaskId.make("user-parent-unfinished"),
        projectId,
        title: "Parent with an unfinished part",
      });
      yield* tasks.create({
        id: TaskId.make("user-parent-unfinished-part"),
        projectId,
        title: "Unfinished part",
        parentTaskId: parent.task.id,
      });

      const error = yield* Effect.flip(
        tasks.setStatus({
          id: parent.task.id,
          status: "done",
          actor: { type: "user" },
        }),
      );
      assert.instanceOf(error, TaskError);
      assert.match(error.message, /Every part has to be done or cancelled first/);
    }),
  );

  it.effect("the user cannot mark a confirmation-waiting task done by hand", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;
      const waiting = yield* tasks.create({
        id: TaskId.make("user-waiting-confirmation"),
        projectId,
        title: "Waiting for confirmation",
        requiresConfirmation: true,
      });

      const error = yield* Effect.flip(
        tasks.setStatus({
          id: waiting.task.id,
          status: "done",
          actor: { type: "user" },
        }),
      );
      assert.instanceOf(error, TaskError);
      assert.match(error.message, /waiting for the user to confirm/);
    }),
  );

  it.effect("list pages by limit and cursor, caps the limit, and bounds updates per task", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;
      const project = ProjectId.make("project-paging");

      for (let index = 0; index < 5; index++) {
        const created = yield* tasks.create({
          id: TaskId.make(`page-${index}`),
          projectId: project,
          title: `Page ${index}`,
        });
        yield* tasks.addUpdate({
          id: created.task.id,
          kind: "note",
          message: `update ${index}`,
          actor: { type: "agent" },
        });
      }

      const first = yield* tasks.list({ projectId: project, limit: 2, updatesPerTask: 0 });
      assert.strictEqual(first.tasks.length, 2);
      assert.isDefined(first.nextCursor);
      assert.deepStrictEqual(
        first.tasks.map((task) => task.updates.length),
        [0, 0],
      );

      const second = yield* tasks.list({
        projectId: project,
        limit: 2,
        cursor: first.nextCursor,
        updatesPerTask: 2,
      });
      assert.strictEqual(second.tasks.length, 2);
      // Each task carries its created entry plus the note added after.
      assert.deepStrictEqual(
        second.tasks.map((task) =>
          task.updates.map((update) => update.message).filter((m) => m.startsWith("update")),
        ),
        [["update 2"], ["update 3"]],
      );

      const capped = yield* tasks.list({ projectId: project, limit: 10_000 });
      assert.strictEqual(capped.tasks.length, 5);
      assert.isUndefined(capped.nextCursor);
      assert.isTrue(TASK_LIST_MAX_LIMIT >= 5);
    }),
  );

  it.effect("detail returns the whole update history, past the list bound", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;
      const project = ProjectId.make("project-history");

      const created = yield* tasks.create({ projectId: project, title: "Chatty" });
      for (let index = 0; index < 55; index++) {
        yield* tasks.addUpdate({
          id: created.task.id,
          kind: "note",
          message: `note ${index}`,
          actor: { type: "agent" },
        });
      }

      const detail = yield* tasks.detail({ id: created.task.id });
      const notes = detail.task.updates.filter((update) => update.message.startsWith("note "));
      assert.strictEqual(notes.length, 55);
      assert.strictEqual(notes[0]?.message, "note 0");

      const listed = yield* tasks.list({ projectId: project, updatesPerTask: 3 });
      assert.strictEqual(listed.tasks[0]?.updates.length, 3);
      assert.strictEqual(listed.tasks[0]?.updates[2]?.message, "note 54");
    }),
  );

  it.effect("subscribeList only wakes for its own project", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;
      const mine = ProjectId.make("project-mine");
      const theirs = ProjectId.make("project-theirs");

      yield* tasks.create({ projectId: mine, title: "Mine" });

      const emissions = yield* Ref.make(0);
      const firstEmission = yield* Deferred.make<void>();
      const secondEmission = yield* Deferred.make<void>();
      yield* tasks.subscribeList({ projectId: mine }).pipe(
        Stream.tap(() =>
          Ref.updateAndGet(emissions, (count) => count + 1).pipe(
            Effect.tap((count) =>
              count >= 2
                ? Deferred.succeed(secondEmission, undefined)
                : Deferred.succeed(firstEmission, undefined),
            ),
          ),
        ),
        Stream.runDrain,
        Effect.forkChild,
      );

      // Wait for the initial read, so the subscription is live before writing.
      yield* Deferred.await(firstEmission);

      yield* tasks.create({ projectId: theirs, title: "Theirs" });
      yield* Effect.yieldNow;
      assert.strictEqual(yield* Ref.get(emissions), 1);

      yield* tasks.create({ projectId: mine, title: "Mine again" });
      yield* Deferred.await(secondEmission);
      assert.strictEqual(yield* Ref.get(emissions), 2);
    }),
  );

  it.effect("addUpdate stores the agent's message alongside a status change", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;

      const part = yield* tasks.create({ projectId, title: "Review me" });
      const result = yield* tasks.addUpdate({
        id: part.task.id,
        kind: "progress",
        message: "Tests pass, PR opened",
        status: "in_review",
        actor: { type: "agent" },
      });
      assert.strictEqual(result.task.status, "in_review");
      const agentUpdate = result.task.updates.find((u) => u.message === "Tests pass, PR opened");
      assert.isDefined(agentUpdate);
      assert.strictEqual(agentUpdate?.kind, "progress");
    }),
  );

  it.effect("addUpdate with a refused status writes nothing", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;

      // A part awaiting confirmation it never got: done is refused.
      const item = yield* tasks.create({
        projectId,
        title: "Cannot finish yet",
        requiresConfirmation: true,
      });

      const error = yield* Effect.flip(
        tasks.addUpdate({
          id: item.task.id,
          kind: "progress",
          message: "Trying to finish",
          status: "done",
          needsUser: true,
          artifact: { label: "PR", url: "https://example.com/pr/1" },
          actor: { type: "agent" },
        }),
      );
      assert.instanceOf(error, TaskError);
      assert.match(error.message, /waiting for the user to confirm/);

      const after = yield* tasks.detail({ id: item.task.id });
      assert.strictEqual(after.task.status, "todo");
      assert.isUndefined(after.task.needsUser);
      assert.deepStrictEqual(after.task.artifacts, []);
      assert.isFalse(after.task.updates.some((u) => u.message === "Trying to finish"));
    }),
  );

  it.effect("addUpdate blocked uses the message as the blocked reason", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;

      const part = yield* tasks.create({ projectId, title: "Waiting on a key" });
      const result = yield* tasks.addUpdate({
        id: part.task.id,
        kind: "blocker",
        message: "Need an API key",
        status: "blocked",
        actor: { type: "agent" },
      });
      assert.strictEqual(result.task.status, "blocked");
      assert.strictEqual(result.task.blockedReason, "Need an API key");
      const agentUpdate = result.task.updates.find((u) => u.message === "Need an API key");
      assert.isDefined(agentUpdate);
      assert.strictEqual(agentUpdate?.kind, "blocker");
    }),
  );

  it.effect("a part with a user decision flags its parent until it finishes", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;

      const parent = yield* tasks.create({
        id: TaskId.make("backlog-2"),
        projectId,
        title: "Second backlog",
      });
      yield* tasks.create({
        id: TaskId.make("part-2"),
        projectId,
        title: "Needs a choice",
        parentTaskId: parent.task.id,
        needsUser: true,
      });

      const flagged = yield* tasks.detail({ id: parent.task.id });
      assert.strictEqual(flagged.task.rollup?.needsDecision, true);

      yield* tasks.setStatus({
        id: TaskId.make("part-2"),
        status: "done",
        actor: { type: "agent" },
      });
      const cleared = yield* tasks.detail({ id: parent.task.id });
      assert.strictEqual(cleared.task.rollup?.needsDecision, false);
    }),
  );

  it.effect("a backlog item with no parts can be confirmed", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;

      const parent = yield* tasks.create({
        id: TaskId.make("backlog-no-parts"),
        projectId,
        title: "No parts to track",
        requiresConfirmation: true,
        actor: { type: "agent" },
      });

      const premature = yield* Effect.flip(
        tasks.setStatus({
          id: parent.task.id,
          status: "done",
          actor: { type: "agent" },
        }),
      );
      assert.instanceOf(premature, TaskError);
      assert.match(premature.message, /waiting for the user to confirm/);

      const listed = yield* tasks.list({ projectId });
      const waiting = listed.tasks.find((task) => task.id === parent.task.id);
      assert.deepStrictEqual(waiting?.rollup, {
        partsTotal: 0,
        partsDone: 0,
        needsDecision: false,
        awaitingConfirmation: true,
      });

      const confirmed = yield* tasks.confirm({ id: parent.task.id });
      assert.strictEqual(confirmed.task.status, "done");
      assert.isDefined(confirmed.task.confirmedAt);
    }),
  );

  it.effect("a cancelled part does not block confirmation", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;

      const parent = yield* tasks.create({
        id: TaskId.make("backlog-cancelled-part"),
        projectId,
        title: "Only some parts remain",
        requiresConfirmation: true,
      });
      yield* tasks.create({
        id: TaskId.make("backlog-cancelled-part-a"),
        projectId,
        title: "Part A",
        parentTaskId: parent.task.id,
      });
      yield* tasks.create({
        id: TaskId.make("backlog-cancelled-part-b"),
        projectId,
        title: "Part B",
        parentTaskId: parent.task.id,
      });

      yield* tasks.setStatus({
        id: TaskId.make("backlog-cancelled-part-a"),
        status: "done",
        actor: { type: "agent" },
      });
      yield* tasks.setStatus({
        id: TaskId.make("backlog-cancelled-part-b"),
        status: "cancelled",
        actor: { type: "user" },
      });

      const listed = yield* tasks.list({ projectId });
      const waiting = listed.tasks.find((task) => task.id === parent.task.id);
      assert.deepStrictEqual(waiting?.rollup, {
        partsTotal: 2,
        partsDone: 1,
        needsDecision: false,
        awaitingConfirmation: true,
      });

      const confirmed = yield* tasks.confirm({ id: parent.task.id });
      assert.strictEqual(confirmed.task.status, "done");
      assert.isDefined(confirmed.task.confirmedAt);
    }),
  );
});

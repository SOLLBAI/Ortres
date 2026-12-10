import { assert, it } from "@effect/vitest";
import { ProjectId, TaskError, TaskId } from "@ortres/contracts";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeSqliteClient from "@ortres/shared/nodeSqliteClient";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";

import { runMigrations } from "../persistence/Migrations.ts";
import * as TaskService from "./TaskService.ts";

const layer = TaskService.layer.pipe(
  Layer.provideMerge(
    Layer.mergeAll(NodeSqliteClient.layer({ filename: ":memory:" }), NodeCrypto.layer),
  ),
);

const projectId = ProjectId.make("project-1");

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

      const userInProgress = yield* Effect.flip(
        tasks.create({
          projectId,
          title: "A person cannot start work",
          status: "in_progress",
          actor: { type: "user" },
        }),
      );
      assert.instanceOf(userInProgress, TaskError);
      assert.match(userInProgress.message, /Only the agent working the task/);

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

import { assert, it } from "@effect/vitest";
import { ProjectId, TeamWorkspaceError } from "@ortres/contracts";
import * as NodeSqliteClient from "@ortres/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as TestClock from "effect/testing/TestClock";

import { runMigrations } from "../persistence/Migrations.ts";
import * as TeamWorkspace from "./TeamWorkspaceService.ts";

const projectId = ProjectId.make("project-1");

const layer = TeamWorkspace.layer.pipe(
  Layer.provideMerge(NodeSqliteClient.layer({ filename: ":memory:" })),
);

it.layer(layer)("TeamWorkspaceService", (it) => {
  it.effect("stores one workspace document per project and updates it in place", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const teams = yield* TeamWorkspace.TeamWorkspaceService;

      const empty = yield* teams.get({ projectId });
      assert.deepStrictEqual(empty, { state: null, updatedAt: null });

      const first = yield* teams.save({ projectId, state: '{"agents":[],"edges":[]}' });
      assert.isString(first.updatedAt);
      assert.strictEqual(first.revision, first.updatedAt);
      assert.notProperty(first, "state");

      const read = yield* teams.get({ projectId });
      assert.strictEqual(read.state, '{"agents":[],"edges":[]}');
      assert.strictEqual(read.updatedAt, first.updatedAt);
      assert.strictEqual(read.revision, first.revision);

      const second = yield* teams.save({
        projectId,
        revision: read.revision,
        state: '{"agents":[{"id":"a"}]}',
      });
      assert.isString(second.revision);

      const reread = yield* teams.get({ projectId });
      assert.strictEqual(reread.state, '{"agents":[{"id":"a"}]}');
    }),
  );

  it.effect("sends a bounded message tail and pages older history without dropping it", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const teams = yield* TeamWorkspace.TeamWorkspaceService;
      const project = ProjectId.make("project-2");
      const messages = Array.from({ length: 100 }, (_, index) => ({
        id: `m${index + 1}`,
        role: "user",
        text: `Message ${index + 1}`,
        at: "2026-01-01T00:00:00.000Z",
      }));
      const state = JSON.stringify({ version: 1, messages: { "agent-1": messages } });

      const saved = yield* teams.save({ projectId: project, state });
      const bounded = yield* teams.get({ projectId: project, messagesPerConversation: 40 });
      const boundedMessages = JSON.parse(bounded.state ?? "{}").messages[
        "agent-1"
      ] as ReadonlyArray<{
        id: string;
      }>;
      assert.deepStrictEqual(bounded.olderMessages, ["agent-1"]);
      assert.strictEqual(boundedMessages.length, 40);
      assert.strictEqual(boundedMessages[0]?.id, "m61");

      const page = yield* teams.get({
        projectId: project,
        messagesWindow: { conversationId: "agent-1", before: "m61", limit: 30 },
      });
      assert.isNull(page.state);
      const pageMessages = page.messages?.["agent-1"] as ReadonlyArray<{ id: string }>;
      assert.strictEqual(pageMessages.length, 30);
      assert.strictEqual(pageMessages[0]?.id, "m31");
      assert.strictEqual(pageMessages[29]?.id, "m60");

      // A browser holding only the bounded tail saves it back; the older history stays on disk.
      yield* teams.save({ projectId: project, revision: saved.revision, state: bounded.state! });
      const full = yield* teams.get({ projectId: project });
      const fullMessages = JSON.parse(full.state ?? "{}").messages["agent-1"] as ReadonlyArray<{
        id: string;
      }>;
      assert.strictEqual(fullMessages.length, 100);
      assert.strictEqual(fullMessages[0]?.id, "m1");
    }),
  );

  it.effect("retains only recent messages, tasks, requests and events", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const teams = yield* TeamWorkspace.TeamWorkspaceService;
      const project = ProjectId.make("project-3");
      const messages = Array.from({ length: 2_105 }, (_, index) => ({
        id: `m${index + 1}`,
        role: "user",
        text: "x",
        at: "2026-01-01T00:00:00.000Z",
      }));
      const tasks = Array.from({ length: 1_105 }, (_, index) => ({ id: `t${index + 1}` }));
      const groupRequests = Array.from({ length: 605 }, (_, index) => ({ id: `r${index + 1}` }));
      const events = Array.from({ length: 255 }, (_, index) => ({ id: `e${index + 1}` }));
      const state = JSON.stringify({
        version: 1,
        messages: { "agent-1": messages },
        tasks,
        groupRequests,
        events,
      });

      yield* teams.save({ projectId: project, state });
      const stored = JSON.parse((yield* teams.get({ projectId: project })).state ?? "{}") as {
        messages: Record<string, ReadonlyArray<{ id: string }>>;
        tasks: ReadonlyArray<{ id: string }>;
        groupRequests: ReadonlyArray<{ id: string }>;
        events: ReadonlyArray<{ id: string }>;
      };
      assert.strictEqual(stored.messages["agent-1"]?.length, 2_000);
      assert.strictEqual(stored.messages["agent-1"]?.[0]?.id, "m106");
      assert.strictEqual(stored.tasks.length, 1_000);
      assert.strictEqual(stored.groupRequests.length, 500);
      assert.strictEqual(stored.events.length, 200);
    }),
  );

  it.effect("keeps conversations a save does not include and merges the ones it does", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const teams = yield* TeamWorkspace.TeamWorkspaceService;
      const project = ProjectId.make("project-merge");
      const at = "2026-01-01T00:00:00.000Z";

      const seeded = yield* teams.save({
        projectId: project,
        state: JSON.stringify({
          agents: [{ id: "a" }],
          edges: [],
          messages: {
            "agent-1": [{ id: "old-1", at }],
            "agent-2": [{ id: "keep-me", at }],
          },
        }),
      });

      // A browser that only knows one conversation saves only that one.
      yield* teams.save({
        projectId: project,
        revision: seeded.revision,
        state: JSON.stringify({
          agents: [{ id: "a" }],
          edges: [],
          messages: { "agent-1": [{ id: "new-2", at: "2026-01-01T00:00:01.000Z" }] },
        }),
      });

      const read = yield* teams.get({ projectId: project });
      const messages = JSON.parse(read.state ?? "{}").messages as Record<
        string,
        ReadonlyArray<{ id: string }>
      >;
      assert.deepStrictEqual(
        messages["agent-1"]?.map((message) => message.id),
        ["old-1", "new-2"],
      );
      assert.deepStrictEqual(
        messages["agent-2"]?.map((message) => message.id),
        ["keep-me"],
      );
    }),
  );

  it.effect("rejects a stale save and keeps the winner's document", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const teams = yield* TeamWorkspace.TeamWorkspaceService;
      const project = ProjectId.make("project-revision");

      const first = yield* teams.save({ projectId: project, state: '{"agents":[]}' });
      // Two writers read the same revision; the second save must not silently win.
      yield* teams.save({
        projectId: project,
        revision: first.revision,
        state: '{"agents":[{"id":"winner"}]}',
      });

      const error = yield* Effect.flip(
        teams.save({
          projectId: project,
          revision: first.revision,
          state: '{"agents":[{"id":"loser"}]}',
        }),
      );
      assert.instanceOf(error, TeamWorkspaceError);
      assert.match(error.message, /revision/);

      const read = yield* teams.get({ projectId: project });
      assert.strictEqual(read.state, '{"agents":[{"id":"winner"}]}');

      // A save with no revision is still refused once a document exists.
      const noRevision = yield* Effect.flip(
        teams.save({ projectId: project, state: '{"agents":[{"id":"sneaky"}]}' }),
      );
      assert.instanceOf(noRevision, TeamWorkspaceError);
      assert.match(noRevision.message, /revision/);
      assert.strictEqual((yield* teams.get({ projectId: project })).state, read.state);

      // The fresh revision accepted, and a revision on a first save is refused.
      const fresh = yield* teams.get({ projectId: project });
      yield* teams.save({
        projectId: project,
        revision: fresh.revision,
        state: '{"agents":[{"id":"refetched"}]}',
      });
      const orphan = yield* Effect.flip(
        teams.save({
          projectId: ProjectId.make("project-revision-new"),
          revision: "anything",
          state: "{}",
        }),
      );
      assert.match(orphan.message, /revision/);
    }),
  );

  it.effect("gives one client the lease on a request, even while two clients race", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const teams = yield* TeamWorkspace.TeamWorkspaceService;
      const project = ProjectId.make("project-claims");
      const requestId = "request-1";

      const first = yield* teams.claimRequest({
        projectId: project,
        requestId,
        clientId: "tab-a",
      });
      assert.deepStrictEqual(first, { claimed: true, ownerId: "tab-a" });

      const second = yield* teams.claimRequest({
        projectId: project,
        requestId,
        clientId: "tab-b",
      });
      assert.deepStrictEqual(second, { claimed: false, ownerId: "tab-a" });

      // The holder renews its own lease.
      const renewed = yield* teams.claimRequest({
        projectId: project,
        requestId,
        clientId: "tab-a",
      });
      assert.strictEqual(renewed.claimed, true);

      const released = yield* teams.releaseRequest({
        projectId: project,
        requestId,
        clientId: "tab-b",
      });
      assert.strictEqual(released.released, false);

      const settled = yield* teams.releaseRequest({
        projectId: project,
        requestId,
        clientId: "tab-a",
        settled: true,
      });
      assert.strictEqual(settled.released, true);

      // The one final answer is recorded: no other client may claim and answer again.
      const afterSettle = yield* teams.claimRequest({
        projectId: project,
        requestId,
        clientId: "tab-b",
      });
      assert.deepStrictEqual(afterSettle, { claimed: false, ownerId: "tab-a" });
    }),
  );

  it.effect("lets another client take a request once its lease expires", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const teams = yield* TeamWorkspace.TeamWorkspaceService;
      const project = ProjectId.make("project-claims-expiry");

      yield* teams.claimRequest({
        projectId: project,
        requestId: "r",
        clientId: "tab-a",
        ttlMs: 1,
      });
      // The service reads the Effect clock, which the test clock controls.
      yield* TestClock.adjust("10 millis");
      const takeover = yield* teams.claimRequest({
        projectId: project,
        requestId: "r",
        clientId: "tab-b",
      });
      assert.deepStrictEqual(takeover, { claimed: true, ownerId: "tab-b" });
    }),
  );
});

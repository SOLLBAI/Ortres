import { assert, it } from "@effect/vitest";
import { ProjectId } from "@t3tools/contracts";
import * as NodeSqliteClient from "@t3tools/shared/nodeSqliteClient";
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
      assert.deepStrictEqual(empty, { state: null, updatedAt: null, revision: 0 });

      const first = yield* teams.save({ projectId, state: '{"agents":[],"edges":[]}' });
      assert.isString(first.updatedAt);
      assert.strictEqual(first.state, '{"agents":[],"edges":[]}');
      assert.strictEqual(first.revision, 1);

      const read = yield* teams.get({ projectId });
      assert.strictEqual(read.state, '{"agents":[],"edges":[]}');
      assert.strictEqual(read.updatedAt, first.updatedAt);
      assert.strictEqual(read.revision, 1);

      const second = yield* teams.save({
        projectId,
        state: '{"agents":[{"id":"a"}]}',
        revision: 1,
      });
      assert.strictEqual(second.state, '{"agents":[{"id":"a"}]}');
      assert.strictEqual(second.revision, 2);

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

      yield* teams.save({ projectId: project, state });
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
      const pageMessages = JSON.parse(page.state ?? "{}").messages["agent-1"] as ReadonlyArray<{
        id: string;
      }>;
      assert.strictEqual(pageMessages.length, 30);
      assert.strictEqual(pageMessages[0]?.id, "m31");
      assert.strictEqual(pageMessages[29]?.id, "m60");

      // A browser holding only the bounded tail saves it back; the older history stays on disk.
      yield* teams.save({ projectId: project, state: bounded.state! });
      const full = yield* teams.get({ projectId: project });
      const fullMessages = JSON.parse(full.state ?? "{}").messages["agent-1"] as ReadonlyArray<{
        id: string;
      }>;
      assert.strictEqual(fullMessages.length, 100);
      assert.strictEqual(fullMessages[0]?.id, "m1");
    }),
  );

  it.effect("rejects a stale save and returns the newer document to merge", () =>
    Effect.gen(function* () {
      yield* runMigrations();
      const teams = yield* TeamWorkspace.TeamWorkspaceService;
      const project = ProjectId.make("project-revision");

      const first = yield* teams.save({
        projectId: project,
        state: '{"agents":[{"id":"a"}],"messages":{}}',
      });
      assert.strictEqual(first.revision, 1);

      // Tab B writes from revision 1, so the server is now at revision 2.
      const second = yield* teams.save({
        projectId: project,
        state: '{"agents":[{"id":"b"}],"messages":{}}',
        revision: 1,
      });
      assert.strictEqual(second.revision, 2);
      assert.strictEqual(second.state, '{"agents":[{"id":"b"}],"messages":{}}');

      // Tab A still holds revision 1: its save must not overwrite tab B's document.
      const stale = yield* teams.save({
        projectId: project,
        state: '{"agents":[{"id":"a2"}],"messages":{}}',
        revision: 1,
      });
      assert.strictEqual(stale.conflict, true);
      assert.strictEqual(stale.revision, 2);
      assert.strictEqual(stale.state, '{"agents":[{"id":"b"}],"messages":{}}');

      const current = yield* teams.get({ projectId: project });
      assert.strictEqual(current.state, '{"agents":[{"id":"b"}],"messages":{}}');
      assert.strictEqual(current.revision, 2);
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

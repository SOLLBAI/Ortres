import { assert, it } from "@effect/vitest";
import { ProjectId } from "@t3tools/contracts";
import * as NodeSqliteClient from "@t3tools/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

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

      const second = yield* teams.save({ projectId, state: '{"agents":[{"id":"a"}]}' });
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
      assert.isNull(page.state);
      const pageMessages = page.messages?.["agent-1"] as ReadonlyArray<{ id: string }>;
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
      const state = JSON.stringify({ version: 1, messages: { "agent-1": messages }, tasks, groupRequests, events });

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
});

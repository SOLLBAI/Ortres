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
      assert.strictEqual(first.state, '{"agents":[],"edges":[]}');

      const read = yield* teams.get({ projectId });
      assert.strictEqual(read.state, '{"agents":[],"edges":[]}');
      assert.strictEqual(read.updatedAt, first.updatedAt);

      const second = yield* teams.save({ projectId, state: '{"agents":[{"id":"a"}]}' });
      assert.strictEqual(second.state, '{"agents":[{"id":"a"}]}');

      const reread = yield* teams.get({ projectId });
      assert.strictEqual(reread.state, '{"agents":[{"id":"a"}]}');
    }),
  );
});

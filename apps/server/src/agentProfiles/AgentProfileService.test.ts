import { type AgentProfileId, AgentProfileError } from "@t3tools/contracts";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Scope from "effect/Scope";

import * as ServerConfig from "../config.ts";
import * as AgentProfiles from "./AgentProfileService.ts";

const withAgentProfiles = <A, E>(
  seeds: Readonly<Record<string, string>>,
  body: Effect.Effect<
    A,
    E,
    | AgentProfiles.AgentProfileService
    | ServerConfig.ServerConfig
    | FileSystem.FileSystem
    | Path.Path
    | Scope.Scope
  >,
) =>
  Effect.gen(function* () {
    const fs = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const baseDir = yield* fs.makeTempDirectoryScoped({ prefix: "t3code-agent-profiles-" });
    const config = ServerConfig.layerTest(process.cwd(), baseDir);
    const { agentProfilesDir } = yield* ServerConfig.ServerConfig.pipe(Effect.provide(config));
    yield* fs.makeDirectory(agentProfilesDir, { recursive: true });
    for (const [filename, contents] of Object.entries(seeds)) {
      yield* fs.writeFileString(path.join(agentProfilesDir, filename), contents);
    }
    return yield* body.pipe(Effect.provide(AgentProfiles.layer.pipe(Layer.provideMerge(config))));
  }).pipe(Effect.provide(NodeServices.layer));

const service = AgentProfiles.AgentProfileService;

const reviewer = { name: "Người review", instructions: "Review the diff for bugs." };

describe("agent profiles", () => {
  it.effect("slugs ids from names and never hands out a taken one", () =>
    withAgentProfiles(
      {},
      Effect.gen(function* () {
        const profiles = yield* service;
        const first = yield* profiles.create(reviewer);
        const second = yield* profiles.create(reviewer);
        assert.equal(first.id, "nguoi-review");
        assert.equal(second.id, "nguoi-review-2");
        assert.deepEqual(
          (yield* profiles.list).profiles.map((profile) => profile.id),
          ["nguoi-review", "nguoi-review-2"],
        );
      }),
    ),
  );

  it.effect("rejects an edit started from an older revision", () =>
    withAgentProfiles(
      {},
      Effect.gen(function* () {
        const profiles = yield* service;
        const created = yield* profiles.create(reviewer);
        const updated = yield* profiles.update({
          ...reviewer,
          id: created.id,
          instructions: "Only flag real bugs.",
          expectedRevision: created.revision,
        });
        assert.equal(updated.file.createdAt, created.file.createdAt);
        assert.notEqual(updated.revision, created.revision);

        const stale = yield* profiles
          .update({ ...reviewer, id: created.id, expectedRevision: created.revision })
          .pipe(Effect.flip);
        assert.instanceOf(stale, AgentProfileError);
        assert.equal(stale.reason, "stale-revision");
      }),
    ),
  );

  it.effect("deletes only archived profiles and retires their ids", () =>
    withAgentProfiles(
      {},
      Effect.gen(function* () {
        const profiles = yield* service;
        const created = yield* profiles.create(reviewer);
        const refused = yield* profiles.delete(created.id).pipe(Effect.flip);
        assert.equal(refused.reason, "not-archived");

        const archived = yield* profiles.setArchived({ id: created.id, archived: true });
        assert.isNotNull(archived.file.archivedAt);
        const restored = yield* profiles.setArchived({ id: created.id, archived: false });
        assert.isNull(restored.file.archivedAt);

        yield* profiles.setArchived({ id: created.id, archived: true });
        yield* profiles.delete(created.id);
        assert.isUndefined(yield* profiles.find(created.id));

        const recreated = yield* profiles.create(reviewer);
        assert.equal(recreated.id, "nguoi-review-2");
      }),
    ),
  );

  it.effect("reports unusable files and lets them be deleted", () =>
    withAgentProfiles(
      { "broken.json": "{ not json", "notes.txt": "ignored" },
      Effect.gen(function* () {
        const profiles = yield* service;
        assert.deepEqual((yield* profiles.list).issues, [
          { id: "broken" as AgentProfileId, reason: "invalid" },
        ]);
        yield* profiles.delete("broken" as AgentProfileId);
        assert.deepEqual((yield* profiles.list).issues, []);
      }),
    ),
  );

  it.effect("sends archived profiles' instructions and nothing for a missing one", () =>
    withAgentProfiles(
      {},
      Effect.gen(function* () {
        const profiles = yield* service;
        const created = yield* profiles.create(reviewer);
        yield* profiles.setArchived({ id: created.id, archived: true });

        const context = yield* AgentProfiles.agentProfileModelContext(profiles, created.id);
        assert.equal(context.length, 1);
        assert.equal(context[0]?.key, AgentProfiles.AGENT_PROFILE_CONTEXT_KEY);
        assert.include(context[0]?.text ?? "", "Review the diff for bugs.");

        assert.deepEqual(
          yield* AgentProfiles.agentProfileModelContext(profiles, "gone" as AgentProfileId),
          [],
        );
        assert.deepEqual(yield* AgentProfiles.agentProfileModelContext(profiles, undefined), []);
      }),
    ),
  );

  it.effect("requires a known, unarchived profile before a thread can start", () =>
    withAgentProfiles(
      {},
      Effect.gen(function* () {
        const profiles = yield* service;
        const created = yield* profiles.create(reviewer);
        assert.equal((yield* profiles.requireLaunchable(created.id)).id, created.id);

        const unknown = yield* profiles
          .requireLaunchable("missing" as AgentProfileId)
          .pipe(Effect.flip);
        assert.instanceOf(unknown, AgentProfiles.AgentProfileNotLaunchableError);
        assert.equal(unknown.reason, "unknown");

        yield* profiles.setArchived({ id: created.id, archived: true });
        const archived = yield* profiles.requireLaunchable(created.id).pipe(Effect.flip);
        assert.instanceOf(archived, AgentProfiles.AgentProfileNotLaunchableError);
        assert.equal(archived.reason, "archived");
        assert.equal(archived.profileName, reviewer.name);
      }),
    ),
  );

  it.effect("refuses an unusable profile file before a thread can start", () =>
    withAgentProfiles(
      { "broken.json": "{ not json" },
      Effect.gen(function* () {
        const profiles = yield* service;
        const unusable = yield* profiles
          .requireLaunchable("broken" as AgentProfileId)
          .pipe(Effect.flip);
        assert.instanceOf(unusable, AgentProfiles.AgentProfileNotLaunchableError);
        assert.equal(unusable.reason, "unusable");
      }),
    ),
  );
});

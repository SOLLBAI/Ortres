import { type AgentProfileId, AgentProfileError } from "@ortres/contracts";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";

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

  it.effect("waits for another process's write of the folder, then knows what it left", () =>
    withAgentProfiles(
      {},
      Effect.gen(function* () {
        const fs = yield* FileSystem.FileSystem;
        const path = yield* Path.Path;
        const { agentProfilesDir } = yield* ServerConfig.ServerConfig;
        const profiles = yield* service;
        const created = yield* profiles.create(reviewer);
        const held = yield* Deferred.make<void>();
        const written = yield* Deferred.make<void>();
        const other = yield* Effect.forkChild(
          profiles.withFolderLock(
            Effect.gen(function* () {
              yield* Deferred.succeed(held, undefined);
              yield* Deferred.await(written);
              yield* fs.copyFile(
                path.join(agentProfilesDir, `${created.id}.json`),
                path.join(agentProfilesDir, `${created.id}-2.json`),
              );
            }).pipe(Effect.orDie),
          ),
        );
        yield* Deferred.await(held);
        const third = yield* Effect.forkChild(profiles.create(reviewer));
        yield* Effect.yieldNow;
        assert.isUndefined(third.pollUnsafe());
        yield* Deferred.succeed(written, undefined);
        yield* Fiber.join(other);
        assert.isDefined(yield* profiles.find(`${created.id}-2` as AgentProfileId));
        assert.equal((yield* Fiber.join(third)).id, `${created.id}-3`);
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

  it.effect("retires an id when its file is manually deleted, preventing reuse", () =>
    withAgentProfiles(
      {},
      Effect.gen(function* () {
        const profiles = yield* service;
        const created = yield* profiles.create(reviewer);
        yield* profiles.setArchived({ id: created.id, archived: true });
        yield* profiles.delete(created.id);
        assert.equal(yield* profiles.find(created.id), undefined);

        // Wipe the retired ids file so the id is no longer recorded as retired,
        // simulating a manual file delete that bypassed the service.
        const fs = yield* FileSystem.FileSystem;
        const { agentProfilesDir } = yield* ServerConfig.ServerConfig;
        yield* fs.remove(`${agentProfilesDir}/${created.id}.json`, { force: true });
        yield* fs.remove(`${agentProfilesDir}/.retired-ids.json`, { force: true });

        // A refresh must detect the missing profile and retire its id again.
        yield* profiles.list;

        const recreated = yield* profiles.create(reviewer);
        assert.notEqual(recreated.id, created.id);
      }),
    ),
  );

  it.effect("preserves a corrupt retired ids file instead of wiping it", () =>
    withAgentProfiles(
      {
        ".retired-ids.json": "{ not valid json",
        "good.json": JSON.stringify({ name: "Good", instructions: "ok" }),
      },
      Effect.gen(function* () {
        const profiles = yield* service;
        // The corrupt retired file is read as empty but preserved on disk.
        const list = yield* profiles.list;
        assert.equal(list.profiles.length, 1);
        assert.equal(list.profiles[0]?.id, "good");

        // Deleting a profile must not overwrite the corrupt retired file.
        yield* profiles.setArchived({ id: "good" as AgentProfileId, archived: true });
        yield* profiles.delete("good" as AgentProfileId);

        const fs = yield* FileSystem.FileSystem;
        const { agentProfilesDir } = yield* ServerConfig.ServerConfig;
        const raw = yield* fs.readFileString(`${agentProfilesDir}/.retired-ids.json`);
        assert.equal(raw, "{ not valid json");
      }),
    ),
  );

  it.effect("does not block streamChanges on a synchronous folder rescan", () =>
    withAgentProfiles(
      {},
      Effect.gen(function* () {
        const profiles = yield* service;
        // streamChanges must resolve without a blocking refresh; it reads the published
        // snapshot instead of rescanning the folder.
        const first = yield* Stream.runHead(profiles.streamChanges).pipe(
          Effect.map(Option.getOrThrow),
        );
        assert.deepEqual(first.profiles, []);
      }),
    ),
  );
});

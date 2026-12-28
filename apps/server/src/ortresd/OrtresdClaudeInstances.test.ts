import { assert, it } from "@effect/vitest";
import { ProviderInstanceId } from "@ortres/contracts";
import type { ProviderUsageLimitsReport } from "@ortres/provider-core/server/snapshot";
import * as Effect from "effect/Effect";

import * as OrtresdClaudeInstances from "./OrtresdClaudeInstances.ts";

const providerInstanceId = ProviderInstanceId.make("claudeAgent");
const worker = { executablePath: "node", isExecutable: false, entry: "/server/worker.ts" };

/** `claudeAgent` is the only Claude instance. */
const run = <A, E>(
  test: (
    handlers: Effect.Success<typeof OrtresdClaudeInstances.makeHandlers>,
    seen: {
      readonly started: Array<string>;
      readonly reports: Array<ProviderUsageLimitsReport>;
      readonly routed: Array<string | null>;
    },
  ) => Effect.Effect<A, E>,
) =>
  Effect.gen(function* () {
    const seen = {
      started: [] as Array<string>,
      reports: [] as Array<ProviderUsageLimitsReport>,
      routed: [] as Array<string | null>,
    };
    const registry = yield* OrtresdClaudeInstances.OrtresdClaudeInstances;
    const handlers = yield* OrtresdClaudeInstances.makeHandlers;
    assert.strictEqual(
      (yield* Effect.exit(handlers.orchestrationClaude({ op: "worker" })))._tag,
      "Failure",
    );
    yield* registry.register({
      worker: Effect.succeed(worker),
      instance: (instanceId) =>
        Effect.succeed(
          instanceId === providerInstanceId
            ? {
                snapshot: {
                  applyUsageLimits: (report) => Effect.sync(() => void seen.reports.push(report)),
                },
                claudeSessions: {
                  catalog: Effect.succeed({
                    models: [{ model: { slug: "opus", shortName: undefined } }],
                    overageIncluded: "Opus",
                  }),
                  reportedModels: (cwd) =>
                    Effect.sync(() => {
                      seen.routed.push(cwd);
                      return [{ value: "haiku", resolvedModel: "us.haiku" }];
                    }),
                  started: (cwd) => Effect.sync(() => void seen.started.push(cwd)),
                },
              }
            : undefined,
        ),
    });
    return yield* test(handlers, seen);
  }).pipe(Effect.provide(OrtresdClaudeInstances.layer));

it.effect("answers for the instance that ortresd runs a session of", () =>
  run(({ orchestrationClaude: ask, orchestrationClaudeModels: models }, seen) =>
    Effect.gen(function* () {
      assert.deepStrictEqual(yield* ask({ op: "worker" }), worker);
      assert.deepStrictEqual(yield* ask({ op: "catalog", providerInstanceId }), {
        models: [{ model: { slug: "opus" } }],
        overageIncluded: "Opus",
      });
      assert.deepStrictEqual(yield* models({ providerInstanceId, cwd: null }), {
        models: [{ value: "haiku", resolvedModel: "us.haiku" }],
      });
      assert.deepStrictEqual(seen.routed, [null]);
      yield* ask({ op: "started", providerInstanceId, cwd: "/repo" });
      assert.deepStrictEqual(seen.started, ["/repo"]);
      const report = { windows: [], checkedAt: "2026-04-10T00:05:00.000Z" };
      yield* ask({ op: "usageLimits", providerInstanceId, report });
      assert.deepStrictEqual(seen.reports, [report]);
    }),
  ),
);

it.effect("refuses an instance that is gone or is not Claude", () =>
  run(({ orchestrationClaude: ask, orchestrationClaudeModels: models }) =>
    Effect.gen(function* () {
      const other = { providerInstanceId: "other" };
      for (const asked of [ask({ op: "catalog", ...other }), models({ ...other, cwd: null })]) {
        assert.strictEqual((yield* Effect.exit(asked))._tag, "Failure");
      }
    }),
  ),
);

it.effect("says why the history could not be read", () =>
  run(({ orchestrationClaude: ask }) =>
    Effect.gen(function* () {
      const history = (method: string, options: string) =>
        ask({ op: "history", method, sessionId: "not-a-session", options });
      assert.deepStrictEqual(yield* history("getSubagentMessages", '{"agentId":"a"}'), {
        result: [],
      });
      const answer = yield* history("forkSession", "{}");
      assert.match((answer as { readonly failed: string }).failed, /not-a-session/);
      assert.strictEqual((yield* Effect.exit(history("getSessionMessages", "{}")))._tag, "Failure");
    }),
  ),
);

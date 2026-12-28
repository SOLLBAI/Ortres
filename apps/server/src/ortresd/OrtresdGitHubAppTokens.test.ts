import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import { assert, it } from "@effect/vitest";
import { DEFAULT_SERVER_SETTINGS } from "@ortres/contracts";
import * as FeatureFlags from "@ortres/shared/FeatureFlags";
import { applyServerSettingsPatch } from "@ortres/shared/serverSettings";
import * as SourceControlRateLimit from "@ortres/source-control-core/server/SourceControlRateLimit";
import * as SourceControlHost from "@ortres/source-control-core/server/SourceControlHost";
import { driver } from "@ortres/source-control-github/server/driver";
import * as TestSourceControlHost from "@ortres/source-control-testing/TestSourceControlHost";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Option from "effect/Option";
import * as References from "effect/References";
import { HttpClient, HttpClientResponse } from "effect/http";

import * as SourceControlBuiltInDrivers from "../sourceControl/builtInDrivers.ts";
import * as OrtresdGitHubAppTokens from "./OrtresdGitHubAppTokens.ts";

const HOUR = 3_600_000;
const SECRETS = ["ghu_current", "ghr_current", "ghu_next", "ghr_next"];

const session = JSON.stringify({
  accessToken: "ghu_current",
  accessTokenExpiresAt: 8 * HOUR,
  refreshToken: "ghr_current",
  refreshTokenExpiresAt: 4_000 * HOUR,
});

const refreshed = {
  access_token: "ghu_next",
  expires_in: 28_800,
  refresh_token: "ghr_next",
  refresh_token_expires_in: 15_897_600,
};

/** The handlers over the real GitHub driver, with a fake GitHub behind it. */
const harness = (options: {
  readonly reply?: { readonly status?: number; readonly body: unknown };
  readonly gate?: Effect.Effect<void>;
  readonly signedIn?: boolean;
}) => {
  const paths: Array<string> = [];
  const logs: Array<string> = [];
  const http = HttpClient.make((request) =>
    Effect.suspend(() => {
      paths.push(new URL(request.url).pathname);
      return options.gate ?? Effect.void;
    }).pipe(
      Effect.map(() =>
        HttpClientResponse.fromWeb(
          request,
          new Response(JSON.stringify(options.reply?.body ?? refreshed), {
            status: options.reply?.status ?? 200,
            headers: { "content-type": "application/json" },
          }),
        ),
      ),
    ),
  );
  const host = TestSourceControlHost.layer({
    // The driver asks `gh` for a unix socket to reach GitHub through; there is none.
    process: { run: () => Effect.succeed(TestSourceControlHost.processOutput("")) },
    settings: applyServerSettingsPatch(DEFAULT_SERVER_SETTINGS, {
      sourceControlHosts: {
        github: { signIns: options.signedIn === false ? {} : { "github.com": session } },
      },
    }),
  });
  const drivers = Layer.effect(
    SourceControlBuiltInDrivers.SourceControlDrivers,
    Effect.map(driver.make, (instance) => [{ driver, instance }]),
  );
  const layer = drivers.pipe(
    Layer.provideMerge(host),
    Layer.provide(SourceControlRateLimit.layer),
    Layer.provide(NodeCrypto.layer),
    Layer.provide(FileSystem.layerNoop({})),
    Layer.provide(FeatureFlags.layerTest({ githubAppClientId: Option.some("Iv-test-client") })),
    Layer.provide(Layer.succeed(HttpClient.HttpClient, http)),
    Layer.provideMerge(
      Layer.mergeAll(
        Logger.layer([
          Logger.make(({ message, cause, fiber }) => {
            const annotations = fiber.getRef(References.CurrentLogAnnotations);
            logs.push(JSON.stringify([message, Cause.pretty(cause), annotations]));
          }),
        ]),
        Layer.succeed(References.MinimumLogLevel, "All"),
      ),
    ),
  );
  return { layer, paths, logs };
};

const savedSession = Effect.gen(function* () {
  const host = yield* SourceControlHost.SourceControlHost;
  return JSON.stringify((yield* host.settings.get).sourceControlHosts.github);
});

it.effect("answers the signed-in token, and null when not signed in", () =>
  Effect.gen(function* () {
    for (const signedIn of [true, false]) {
      const { layer, paths } = harness({ signedIn });
      const answer = yield* Effect.gen(function* () {
        const handlers = yield* OrtresdGitHubAppTokens.makeHandlers;
        return yield* handlers.githubAppToken({ host: "github.com" });
      }).pipe(Effect.provide(layer));
      assert.deepStrictEqual(answer, { token: signedIn ? "ghu_current" : null });
      assert.deepStrictEqual(paths, []);
    }
  }),
);

it.effect("refreshes a refused token once, and saves the new pair", () => {
  const { layer, paths, logs } = harness({});
  return Effect.gen(function* () {
    const handlers = yield* OrtresdGitHubAppTokens.makeHandlers;
    const request = { host: "github.com", rejected: "ghu_current" };
    const answers = yield* Effect.all(
      [handlers.githubAppToken(request), handlers.githubAppToken(request)],
      { concurrency: "unbounded" },
    );
    assert.deepStrictEqual(answers, [{ token: "ghu_next" }, { token: "ghu_next" }]);
    assert.deepStrictEqual(yield* handlers.githubAppToken(request), { token: "ghu_next" });
    assert.deepStrictEqual(paths, ["/login/oauth/access_token"]);
    assert.include(yield* savedSession, "ghr_next");
    for (const secret of SECRETS) assert.notInclude(logs.join("\n"), secret);
  }).pipe(Effect.scoped, Effect.provide(layer));
});

it.effect("finishes and saves a refresh whose request is given up on", () =>
  Effect.gen(function* () {
    const requested = yield* Deferred.make<void>();
    const answer = yield* Deferred.make<void>();
    const { layer, paths } = harness({
      gate: Deferred.succeed(requested, undefined).pipe(Effect.andThen(Deferred.await(answer))),
    });
    yield* Effect.gen(function* () {
      const handlers = yield* OrtresdGitHubAppTokens.makeHandlers;
      const request = { host: "github.com", rejected: "ghu_current" };
      const first = yield* Effect.forkChild(handlers.githubAppToken(request));
      yield* Deferred.await(requested);
      yield* Fiber.interrupt(first);
      yield* Deferred.succeed(answer, undefined);
      // Queues behind the abandoned refresh, so it returns only once that one has saved.
      assert.deepStrictEqual(yield* handlers.githubAppToken(request), { token: "ghu_next" });
      assert.include(yield* savedSession, "ghr_next");
      assert.strictEqual(paths.length, 1);
    }).pipe(Effect.scoped, Effect.provide(layer));
  }),
);

it.effect("fails with a fixed message, never null, when the refresh fails", () =>
  Effect.gen(function* () {
    for (const reply of [{ status: 502, body: {} }, { body: { error: "server_error" } }]) {
      const { layer, logs } = harness({ reply });
      const exit = yield* Effect.gen(function* () {
        const handlers = yield* OrtresdGitHubAppTokens.makeHandlers;
        return yield* handlers.githubAppToken({ host: "github.com", rejected: "ghu_current" });
      }).pipe(Effect.scoped, Effect.provide(layer), Effect.exit);
      assert.isTrue(Exit.isFailure(exit));
      if (Exit.isFailure(exit)) {
        const failure = Cause.pretty(exit.cause);
        assert.include(failure, "Could not read the GitHub app sign-in");
        for (const secret of SECRETS) assert.notInclude(failure, secret);
      }
      for (const secret of SECRETS) assert.notInclude(logs.join("\n"), secret);
    }
  }),
);

it.effect("saves and drops the session ortresd's sign-in got", () => {
  const { layer, paths, logs } = harness({ signedIn: false });
  return Effect.gen(function* () {
    const handlers = yield* OrtresdGitHubAppTokens.makeHandlers;
    yield* handlers.githubAppSaveSignIn({ host: "github.com", session });
    assert.deepStrictEqual(yield* handlers.githubAppToken({ host: "github.com" }), {
      token: "ghu_current",
    });
    yield* handlers.githubAppSaveSignIn({ host: "github.com", session: null });
    assert.deepStrictEqual(yield* handlers.githubAppToken({ host: "github.com" }), {
      token: null,
    });

    const broken = yield* handlers
      .githubAppSaveSignIn({ host: "github.com", session: "ghr_current" })
      .pipe(Effect.exit);
    assert.isTrue(Exit.isFailure(broken));
    if (Exit.isFailure(broken)) assert.notInclude(Cause.pretty(broken.cause), "ghr_current");
    assert.deepStrictEqual(paths, []);
    for (const secret of SECRETS) assert.notInclude(logs.join("\n"), secret);
  }).pipe(Effect.scoped, Effect.provide(layer));
});

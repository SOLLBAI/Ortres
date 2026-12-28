import { assert, it } from "@effect/vitest";
import {
  ProjectId,
  PullRequestOperationError,
  TextGenerationError,
  type PullRequestRef,
  type PullRequestStack,
} from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import { RpcTest } from "effect/rpc";
import * as TestClock from "effect/testing/TestClock";

import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as PullRequestReviewGuideService from "../pullRequest/PullRequestReviewGuideService.ts";
import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as TextGeneration from "../textGeneration/TextGeneration.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdReviewGuides from "./OrtresdReviewGuides.ts";

const reference: PullRequestRef = {
  projectId: ProjectId.make("p1"),
  repository: "acme/web",
  number: 7,
};
const nothing = { guide: null, run: null, currentHeadSha: "abc" };
const refused = new PullRequestOperationError({ operation: "detail", detail: "Not here." });

/** The proxy and the handlers it fills, beside an ortresd that answers with `ortresd`. */
const setup = Effect.fn("setup")(function* (ortresd: Record<string, () => Effect.Effect<unknown>>) {
  const calls: Array<unknown> = [];
  const note = <A>(call: unknown, value: A) => Effect.sync(() => (calls.push(call), value));
  const client = yield* RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, {
    disableFatalDefects: true,
  }).pipe(
    Effect.provide(
      OrtresdInternal.OrtresdInternalRpcs.toLayer({
        ...OrtresdInternalTestkit.tableDeferrals,
        ...ortresd,
      } as never),
    ),
  );
  const handlers = yield* OrtresdReviewGuides.makeHandlers;
  const guides = yield* PullRequestReviewGuideService.PullRequestReviewGuideService.pipe(
    Effect.provide(
      OrtresdReviewGuides.layerProxy.pipe(
        Layer.provide(
          Layer.mergeAll(
            Layer.succeed(OrtresdInternal.OrtresdInternal, client),
            Layer.mock(PullRequestReviewGuideService.PullRequestReviewGuideService)({
              get: () => note("get here", nothing),
              generate: () => note("generate here", { ...nothing, started: true }),
            }),
            Layer.mock(PullRequestService.PullRequestService)({
              withRoutingCredential: (input, work) =>
                input.number === 8 ? Effect.fail(refused) : work,
              stack: () => note("stack", null as PullRequestStack | null),
              invalidate: (input) => note(input, undefined),
            }),
            Layer.mock(ProviderRegistry.ProviderRegistry)({ getProviders: Effect.succeed([]) }),
            Layer.mock(TextGeneration.TextGeneration)({
              generateReviewGuide: (input) =>
                input.number === 8
                  ? Effect.fail(
                      new TextGenerationError({
                        operation: "generateReviewGuide",
                        detail: "The model is gone.",
                      }),
                    )
                  : note(input, { stops: [] }),
            }),
            ServerSettings.layerTest({
              reviewGuidesEnabled: true,
              reviewGuideInstructions: "Mind the memory.",
            }),
          ),
        ),
      ),
    ),
  );
  return { calls, guides, handlers };
});

it.effect("asks ortresd for a guide and for a new one", () =>
  Effect.gen(function* () {
    const { calls, guides } = yield* setup({
      "internal.reviewGuides.get": () => Effect.succeed(nothing),
      "internal.reviewGuides.generate": () => Effect.succeed({ ...nothing, started: false }),
    });
    assert.deepStrictEqual(yield* guides.get(reference), nothing);
    assert.deepStrictEqual(yield* guides.generate(reference), { ...nothing, started: false });
    assert.deepStrictEqual(calls, []);
  }).pipe(Effect.scoped),
);

it.effect("keeps the guides here when ortresd defers", () =>
  Effect.gen(function* () {
    const { calls, guides } = yield* setup({});
    yield* guides.get(reference);
    yield* guides.generate(reference);
    assert.deepStrictEqual(calls, ["get here", "generate here"]);
  }).pipe(Effect.scoped),
);

it.effect("never writes a guide here because ortresd failed", () =>
  Effect.gen(function* () {
    const { calls, guides } = yield* setup({
      "internal.reviewGuides.get": () => Effect.fail(refused) as never,
      "internal.reviewGuides.generate": () => Effect.die("ortresd could not answer"),
    });
    const error = yield* Effect.flip(guides.get(reference));
    assert.strictEqual(error.message, refused.message);
    assert.isTrue(Exit.isFailure(yield* Effect.exit(guides.generate(reference))));
    assert.deepStrictEqual(calls, []);
  }).pipe(Effect.scoped),
);

it.effect("says so when ortresd does not answer in time", () =>
  Effect.gen(function* () {
    const { calls, guides } = yield* setup({
      "internal.reviewGuides.generate": () => Effect.never,
    });
    const asked = yield* Effect.forkChild(Effect.flip(guides.generate(reference)));
    yield* TestClock.adjust("2 minutes");
    const error = yield* Fiber.join(asked);
    assert.strictEqual(error._tag, "PullRequestOperationError");
    assert.deepStrictEqual(calls, []);
  }).pipe(Effect.scoped),
);

it.effect("tells ortresd whether and with what a guide is written", () =>
  Effect.gen(function* () {
    const { handlers } = yield* setup({});
    const settings = yield* ServerSettings.ServerSettingsService.pipe(
      Effect.flatMap((service) => service.getSettings),
      Effect.provide(ServerSettings.layerTest()),
    );
    assert.deepStrictEqual(yield* handlers.reviewGuidePlan!({ projectId: "p1" }), {
      enabled: true,
      instructions: "Mind the memory.",
      modelSelection: settings.textGenerationModelSelection,
    });
  }).pipe(Effect.scoped),
);

it.effect("reads a pull request for ortresd, or says why it could not", () =>
  Effect.gen(function* () {
    const { calls, handlers } = yield* setup({});
    const read = (read: string, input: unknown) =>
      handlers.reviewGuidePullRequest!({ read, reference: input });
    assert.deepStrictEqual(yield* read("stack", reference), { value: null });
    assert.deepStrictEqual(yield* read("invalidate", reference), { value: null });
    assert.deepStrictEqual(yield* read("account", { ...reference, number: 8 }), {
      error: { _tag: "PullRequestOperationError", operation: "detail", detail: "Not here." },
    });
    assert.deepStrictEqual(calls, ["stack", { reference }]);
    assert.isTrue(Exit.isFailure(yield* Effect.exit(read("diff", reference))));
  }).pipe(Effect.scoped),
);

it.effect("runs the model with exactly what ortresd gives it", () =>
  Effect.gen(function* () {
    const { calls, handlers } = yield* setup({});
    const input = {
      cwd: "/worktrees/review-guide-1/checkout",
      projectCwd: "/web",
      projectId: "p1",
      modelSelection: { instanceId: "claudeAgent", model: "claude-haiku-4-5" },
      number: 7,
      title: "Speed up the list",
      description: "",
      baseBranch: "main",
      baseCommit: "abc",
      settledReview: "",
      instructions: "",
      stack: [{ number: 7, title: null, headSha: null, state: "open" }],
    };
    assert.deepStrictEqual(yield* handlers.reviewGuideWrite!(input), { value: { stops: [] } });
    assert.deepStrictEqual(calls, [input]);
    assert.deepStrictEqual(yield* handlers.reviewGuideWrite!({ ...input, number: 8 }), {
      error: { detail: "The model is gone." },
    });
  }).pipe(Effect.scoped),
);

import { BranchNamingMode, ChatAttachment, ModelSelection, ProjectId } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as TextGeneration from "../textGeneration/TextGeneration.ts";

type Generation = TextGeneration.TextGeneration["Service"];

/**
 * Text generation is built above `layerVcs`, where ortresd's requests are served. `layerVcs`
 * provides this service empty and `layerRegister`, next to the runtime, fills it.
 */
export class OrtresdThreadTitles extends Context.Service<
  OrtresdThreadTitles,
  {
    readonly register: (generation: Generation) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly generation: Effect.Effect<Generation>;
  }
>()("ortres/ortresd/OrtresdThreadTitles") {}

export const layer = Layer.sync(OrtresdThreadTitles, () => {
  let registered: Generation | null = null;
  return {
    register: Effect.fn("OrtresdThreadTitles.register")(function* (generation: Generation) {
      yield* Effect.sync(() => {
        registered = generation;
      });
    }),
    generation: Effect.suspend(() =>
      registered === null
        ? Effect.die("The text generation is not registered yet")
        : Effect.succeed(registered),
    ),
  };
});

export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const titles = yield* OrtresdThreadTitles;
    yield* titles.register(yield* TextGeneration.TextGeneration);
  }),
);

/** `ThreadTitleGenerationInput`. */
const decodeTitle = Schema.decodeUnknownEffect(
  Schema.Struct({
    cwd: Schema.String,
    modelSelection: ModelSelection,
    projectId: ProjectId,
    message: Schema.String,
    linkedContext: Schema.optionalKey(Schema.String),
    projectTitle: Schema.optionalKey(Schema.String),
    previousTitle: Schema.optionalKey(Schema.String),
    forkSource: Schema.optionalKey(Schema.Struct({ title: Schema.String, history: Schema.String })),
    attachments: Schema.optionalKey(Schema.Array(ChatAttachment)),
    instructions: Schema.optionalKey(Schema.String),
  }),
);
/** `BranchNameGenerationInput`. */
const decodeBranchName = Schema.decodeUnknownEffect(
  Schema.Struct({
    naming: Schema.Struct({
      mode: BranchNamingMode,
      prefix: Schema.String,
      instructions: Schema.String,
    }),
    cwd: Schema.String,
    message: Schema.String,
    attachments: Schema.Array(ChatAttachment),
    modelSelection: ModelSelection,
    projectId: ProjectId,
  }),
);
const decodeProject = Schema.decodeUnknownEffect(Schema.Struct({ projectId: ProjectId }));

/** What a turn that ortresd ran still has this server do. */
export const makeHandlers = Effect.gen(function* () {
  const titles = yield* OrtresdThreadTitles;
  const pullRequests = yield* PullRequestService.PullRequestService;
  return {
    orchestrationTitle: Effect.fn("OrtresdThreadTitles.orchestrationTitle")(function* (
      payload: unknown,
    ) {
      const input = yield* decodeTitle(payload).pipe(Effect.orDie);
      const generation = yield* titles.generation;
      return yield* generation.generateThreadTitle(input).pipe(
        Effect.map(({ title, needsRefinement }) => ({
          value: { title, needsRefinement: needsRefinement ?? null },
        })),
        Effect.catch((failure) => Effect.succeed({ error: { detail: failure.detail } })),
      );
    }),
    orchestrationBranchName: Effect.fn("OrtresdThreadTitles.orchestrationBranchName")(function* (
      payload: unknown,
    ) {
      const input = yield* decodeBranchName(payload).pipe(Effect.orDie);
      const generation = yield* titles.generation;
      return yield* generation.generateBranchName(input).pipe(
        Effect.map(({ branch }) => ({ value: { branch } })),
        Effect.catch((failure) => Effect.succeed({ error: { detail: failure.detail } })),
      );
    }),
    orchestrationTurnEnded: (payload: unknown) =>
      decodeProject(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ projectId }) => pullRequests.refreshAfterTurn(projectId)),
        Effect.as(null),
      ),
  };
});

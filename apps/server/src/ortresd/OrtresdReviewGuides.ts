import {
  ModelSelection,
  ProjectId,
  PullRequestActivity,
  PullRequestDetail,
  PullRequestOperationError,
  PullRequestRef,
  PullRequestStack,
  PullRequestUnavailableError,
} from "@ortres/contracts";
import { resolveProjectSettings } from "@ortres/shared/projectSettings";
import * as Context from "effect/Context";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as RpcClientError from "effect/rpc/RpcClientError";

import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as PullRequestReviewGuideService from "../pullRequest/PullRequestReviewGuideService.ts";
import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as TextGeneration from "../textGeneration/TextGeneration.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/**
 * When ortresd started this server it keeps the review guides, their runs and their table. This
 * server sends what its tools ask for there, and does for ortresd what needs the providers: it
 * runs the model that writes a guide and says which one that is. It also reads the pull requests
 * of the hosts ortresd does not read.
 */

type Handlers = Readonly<Record<string, (payload: unknown) => Effect.Effect<unknown>>>;

/** What ortresd asks of services built after its requests are served, filled once they are. */
const Collaborators = Context.Reference<{ handlers: Handlers | null }>(
  "ortres/ortresd/OrtresdReviewGuides/Collaborators",
  { defaultValue: () => ({ handlers: null }) },
);

const REQUESTS = ["reviewGuidePlan", "reviewGuidePullRequest", "reviewGuideWrite"] as const;

export const makeHandlers = Effect.gen(function* () {
  const collaborators = yield* Collaborators;
  return Object.fromEntries(
    REQUESTS.map((tag) => [
      tag,
      (payload: unknown) =>
        Effect.suspend(() => {
          const handler = collaborators.handlers?.[tag];
          return handler === undefined
            ? Effect.die("Review guides are not ready yet")
            : handler(payload);
        }),
    ]),
  ) as Handlers;
});

const decodeProject = Schema.decodeUnknownEffect(Schema.Struct({ projectId: ProjectId }));
const decodeRead = Schema.decodeUnknownEffect(
  Schema.Struct({
    read: Schema.Literals(["account", "activity", "detail", "invalidate", "stack"]),
    reference: PullRequestRef,
  }),
);
/** `ReviewGuideGenerationInput`. */
const decodeWrite = Schema.decodeUnknownEffect(
  Schema.Struct({
    cwd: Schema.String,
    projectCwd: Schema.String,
    projectId: ProjectId,
    modelSelection: ModelSelection,
    number: Schema.Number,
    title: Schema.String,
    description: Schema.String,
    baseBranch: Schema.String,
    baseCommit: Schema.String,
    settledReview: Schema.String,
    instructions: Schema.optionalKey(Schema.String),
    stack: Schema.optionalKey(
      Schema.Array(
        Schema.Struct({
          number: Schema.Number,
          title: Schema.NullOr(Schema.String),
          headSha: Schema.NullOr(Schema.String),
          state: Schema.Literals(["open", "closed", "merged"]),
        }),
      ),
    ),
  }),
);
const encodeActivity = Schema.encodeEffect(PullRequestActivity);
const encodeDetail = Schema.encodeEffect(PullRequestDetail);
const encodeStack = Schema.encodeEffect(Schema.NullOr(PullRequestStack));
const encodeError = Schema.encodeEffect(
  Schema.Union([PullRequestUnavailableError, PullRequestOperationError]),
);

const makeCollaboratorHandlers = Effect.gen(function* () {
  const pullRequests = yield* PullRequestService.PullRequestService;
  const serverSettings = yield* ServerSettings.ServerSettingsService;
  const providerRegistry = yield* ProviderRegistry.ProviderRegistry;
  const textGeneration = yield* TextGeneration.TextGeneration;

  const read = ({
    read,
    reference,
  }: Effect.Success<ReturnType<typeof decodeRead>>): Effect.Effect<
    unknown,
    PullRequestService.PullRequestError
  > => {
    switch (read) {
      case "account":
        return Effect.succeed(null);
      case "activity":
        return pullRequests
          .activity(reference)
          .pipe(Effect.flatMap((activity) => encodeActivity(activity).pipe(Effect.orDie)));
      case "detail":
        return pullRequests
          .detail(reference)
          .pipe(Effect.flatMap((detail) => encodeDetail(detail).pipe(Effect.orDie)));
      case "invalidate":
        return pullRequests.invalidate({ reference }).pipe(Effect.as(null));
      case "stack":
        return pullRequests
          .stack(reference)
          .pipe(Effect.flatMap((stack) => encodeStack(stack).pipe(Effect.orDie)));
    }
  };

  return {
    reviewGuidePlan: Effect.fn("OrtresdReviewGuides.plan")(function* (payload: unknown) {
      const { projectId } = yield* decodeProject(payload);
      const [settings, providers] = yield* Effect.all(
        [serverSettings.getSettings, providerRegistry.getProviders],
        { concurrency: "unbounded" },
      );
      const projectSettings = resolveProjectSettings(settings, projectId).settings;
      return {
        enabled: settings.reviewGuidesEnabled,
        instructions: projectSettings.reviewGuideInstructions,
        modelSelection: ServerSettings.resolveReviewGuideModelSelection(
          projectSettings,
          providers,
          projectId,
        ),
      };
    }, Effect.orDie),
    reviewGuidePullRequest: (payload) =>
      decodeRead(payload).pipe(
        Effect.orDie,
        Effect.flatMap((input) =>
          pullRequests.withRoutingCredential(input.reference, read(input)).pipe(
            Effect.map((value) => ({ value })),
            Effect.catch((failure) =>
              encodeError(failure).pipe(
                Effect.orDie,
                Effect.map((error) => ({ error })),
              ),
            ),
          ),
        ),
      ),
    reviewGuideWrite: (payload) =>
      decodeWrite(payload).pipe(
        Effect.orDie,
        Effect.flatMap(textGeneration.generateReviewGuide),
        Effect.map((value) => ({ value })),
        Effect.catch((failure) =>
          Effect.logWarning("Review guide generation failed", { cause: failure }).pipe(
            Effect.as({ error: { detail: failure.detail } }),
          ),
        ),
      ),
  } satisfies Record<(typeof REQUESTS)[number], Handlers[string]>;
});

/** Past what reading a pull request from its host may take. */
const ANSWER_TIMEOUT = Duration.minutes(2);

const isUnanswered = Schema.is(RpcClientError.RpcClientError);

/** `PullRequestReviewGuideService` over the one here, which answers only when ortresd defers. */
export const layerProxy = Layer.effect(
  PullRequestReviewGuideService.PullRequestReviewGuideService,
  Effect.gen(function* () {
    const here = yield* PullRequestReviewGuideService.PullRequestReviewGuideService;
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    const collaborators = yield* Collaborators;
    collaborators.handlers = yield* makeCollaboratorHandlers;

    /** A deferral says that the guides of this whole run are this server's. */
    const byOwner = <A>(
      operation: string,
      there: Effect.Effect<A, PullRequestService.PullRequestError | RpcClientError.RpcClientError>,
      local: Effect.Effect<A, PullRequestService.PullRequestError>,
    ): Effect.Effect<A, PullRequestService.PullRequestError> => {
      const unanswered = (cause: unknown) =>
        new PullRequestOperationError({
          operation,
          detail: "The review guide's server did not answer. Try again.",
          cause,
        });
      return there.pipe(
        Effect.mapError((error) => (isUnanswered(error) ? unanswered(error) : error)),
        Effect.timeoutOrElse({
          duration: ANSWER_TIMEOUT,
          orElse: () => Effect.fail(unanswered(new Error("ortresd did not answer in time"))),
        }),
        Effect.catchCauseIf(
          (cause) => OrtresdInternal.isDeferral(cause),
          () => local,
        ),
      );
    };

    return PullRequestReviewGuideService.PullRequestReviewGuideService.of({
      get: Effect.fn("OrtresdReviewGuides.get")((input) =>
        byOwner("reviewGuide", ortresd["internal.reviewGuides.get"](input), here.get(input)),
      ),
      generate: Effect.fn("OrtresdReviewGuides.generate")((input) =>
        byOwner(
          "generateReviewGuide",
          ortresd["internal.reviewGuides.generate"](input),
          here.generate(input),
        ),
      ),
    });
  }),
);

/** `PullRequestReviewGuideService`, run by ortresd when it started this server. */
export const layerReviewGuideService = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => PullRequestReviewGuideService.layer,
      onSome: () =>
        layerProxy.pipe(
          Layer.provide(PullRequestReviewGuideService.layer),
          Layer.provide(OrtresdInternal.layerFromConfig),
        ),
    }),
  ),
);

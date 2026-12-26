import { CommandId, OrchestrationDispatchCommandError, ProjectId } from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Redacted from "effect/Redacted";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as ProjectCloneTracker from "../project/ProjectCloneTracker.ts";
import * as ProjectEnrichmentService from "../project/ProjectEnrichmentService.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as RepositoryIdentityResolver from "../project/RepositoryIdentityResolver.ts";
import * as SourceControlRepositoryService from "../sourceControl/SourceControlRepositoryService.ts";
import * as VcsStatusBroadcaster from "../vcs/VcsStatusBroadcaster.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import { wireInput } from "./OrtresdTables.ts";

const Create = Schema.Struct({
  projectId: ProjectId,
  title: Schema.String,
  workspaceRoot: Schema.String,
});
const Done = Schema.Struct({ projectId: ProjectId, workspaceRoot: Schema.String });
const Published = Schema.Struct({ cwd: Schema.String });

export type CloneProjectCreated =
  | { readonly status: "created" }
  | { readonly status: "conflict"; readonly conflictingProjectId: ProjectId };

export interface CloneProjects {
  readonly create: (input: typeof Create.Type) => Effect.Effect<CloneProjectCreated>;
  /** Dies when the project does not record the checkout: ortresd then fails the clone. */
  readonly done: (input: typeof Done.Type) => Effect.Effect<void>;
  readonly published: (input: typeof Published.Type) => Effect.Effect<void>;
}

/**
 * The project service is built above `layerVcs`, where ortresd's requests are served. `layerVcs`
 * provides this registry empty and `layerRegister`, next to the runtime, fills it. Until then a
 * request dies, so a clone started by ortresd fails.
 */
export class OrtresdProjectClones extends Context.Service<
  OrtresdProjectClones,
  {
    readonly register: (projects: CloneProjects) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly projects: Effect.Effect<CloneProjects>;
  }
>()("ortres/ortresd/OrtresdProjectClones") {}

export const layer = Layer.sync(OrtresdProjectClones, () => {
  let registered: CloneProjects | null = null;
  return {
    register: Effect.fn("OrtresdProjectClones.register")(function* (projects: CloneProjects) {
      yield* Effect.sync(() => {
        registered = projects;
      });
    }),
    projects: Effect.suspend(() =>
      registered === null
        ? Effect.die("No clone projects are registered yet")
        : Effect.succeed(registered),
    ),
  };
});

/** The project work `projectCloneStart` and `sourceControlPublishRepository` do in ws.ts. */
export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const registry = yield* OrtresdProjectClones;
    const projectService = yield* ProjectService.ProjectService;
    const identities = yield* RepositoryIdentityResolver.RepositoryIdentityResolver;
    const enrichment = yield* ProjectEnrichmentService.ProjectEnrichmentService;
    const vcsStatus = yield* VcsStatusBroadcaster.VcsStatusBroadcaster;
    const refreshGitStatus = (cwd: string) =>
      vcsStatus
        .refreshStatus(cwd)
        .pipe(Effect.ignoreCause({ log: true }), Effect.forkDetach, Effect.asVoid);

    yield* registry.register({
      create: (input) =>
        projectService
          .create({
            commandId: CommandId.make(`project-clone-create:${input.projectId}`),
            projectId: input.projectId,
            title: input.title,
            workspaceRoot: input.workspaceRoot,
            createWorkspaceRootIfMissing: true,
          })
          .pipe(
            Effect.as<CloneProjectCreated>({ status: "created" }),
            Effect.catchTags({
              ProjectConflictError: (error) =>
                Effect.succeed<CloneProjectCreated>({
                  status: "conflict",
                  conflictingProjectId: error.conflictingProjectId,
                }),
            }),
            Effect.orDie,
          ),
      done: (input) =>
        identities.resolve(input.workspaceRoot, { refresh: true }).pipe(
          Effect.andThen(
            projectService.update({
              commandId: CommandId.make(`project-clone-done:${input.projectId}`),
              projectId: input.projectId,
            }),
          ),
          Effect.andThen(refreshGitStatus(input.workspaceRoot)),
          // The folder was empty when the project was created, so the cached enrichment says
          // "no repository" and clients cannot group it yet.
          Effect.andThen(enrichment.invalidate([input.workspaceRoot])),
          Effect.andThen(enrichment.request(input.workspaceRoot)),
          Effect.orDie,
        ),
      published: (input) =>
        identities
          .resolve(input.cwd, { refresh: true })
          .pipe(Effect.andThen(refreshGitStatus(input.cwd))),
    });
  }),
);

/** A cause can quote a remote URL with credentials in it, so ortresd only learns that it failed. */
const FAILED = "Could not update the cloned project";

export const makeHandlers = Effect.gen(function* () {
  const registry = yield* OrtresdProjectClones;
  const handler =
    <T, A>(
      schema: Schema.Codec<T, unknown>,
      run: (projects: CloneProjects, input: T) => Effect.Effect<A>,
    ) =>
    (payload: unknown) =>
      Effect.all([registry.projects, Schema.decodeUnknownEffect(schema)(payload)]).pipe(
        Effect.flatMap(([projects, input]) => run(projects, input)),
        Effect.catchCause((cause) =>
          Effect.logWarning(FAILED, { cause }).pipe(Effect.andThen(Effect.die(FAILED))),
        ),
      );
  return {
    projectCloneCreate: handler(Create, (projects, input) => projects.create(input)),
    projectCloneDone: handler(Done, (projects, input) => projects.done(input)),
    sourceControlPublished: handler(Published, (projects, input) => projects.published(input)),
  };
});

const DISCARD_AGAIN_AFTER = "1 second";

/**
 * `ProjectCloneTracker` over ortresd's, or this server's own when ortresd leaves the clones to it.
 * ortresd settles that once per run, before it takes the first client, so all clones of a run are
 * in one list. A missing answer is never "no clone": a thread would start in half a checkout.
 */
const makeTracker = Effect.gen(function* () {
  const ortresd = yield* OrtresdInternal.OrtresdInternal;
  const own = yield* ProjectCloneTracker.make;
  const repositories = yield* SourceControlRepositoryService.SourceControlRepositoryService;
  const scope = yield* Effect.scope;

  /** `None` when the clones are this server's. */
  const ask = <A, E>(there: Effect.Effect<A, E>) =>
    there.pipe(
      Effect.asSome,
      Effect.catchCauseIf(
        (cause) => OrtresdInternal.isDeferral(cause),
        () => Effect.succeedNone,
      ),
    );
  const get = (projectId: ProjectId) =>
    ask(ortresd["internal.projectClones.get"]({ projectId })).pipe(
      Effect.mapError(
        (cause) =>
          new OrchestrationDispatchCommandError({
            message: "Could not check whether the repository is still being cloned. Try again.",
            cause,
          }),
      ),
    );

  return ProjectCloneTracker.ProjectCloneTracker.of({
    // Prepared here: ortresd passes on the start whose hosts keep their secrets in this server.
    start: Effect.fn("OrtresdProjectClones.start")(function* (input, hooks) {
      if (Option.isNone(yield* get(input.projectId))) return yield* own.start(input, hooks);
      const prepared = yield* repositories.prepareClone(input);
      const { remoteUrl: _, ...request } = input;
      return yield* ortresd["internal.projectClones.start"]({
        input: wireInput(request),
        prepared: { ...prepared, cloneUrl: Redacted.make(prepared.cloneUrl) },
      }).pipe(
        Effect.catchTags({
          RpcClientError: (cause) =>
            new OrchestrationDispatchCommandError({
              message:
                "Could not confirm that the clone started. Check the project before trying again.",
              cause,
            }),
        }),
      );
    }),
    cancel: Effect.fn("OrtresdProjectClones.cancel")(function* (projectId) {
      const cancelled = yield* ask(ortresd["internal.projectClones.cancel"]({ projectId })).pipe(
        Effect.orDie,
      );
      return Option.isSome(cancelled) ? cancelled.value : yield* own.cancel(projectId);
    }),
    retry: Effect.fn("OrtresdProjectClones.retry")(function* (projectId) {
      const retried = yield* ask(ortresd["internal.projectClones.retry"]({ projectId })).pipe(
        Effect.catchTags({ RpcClientError: (error) => Effect.die(error) }),
      );
      return Option.isSome(retried) ? retried.value : yield* own.retry(projectId);
    }),
    // The project is already deleted: its clone must stop however long the connection is lost.
    discard: Effect.fn("OrtresdProjectClones.discard")(function* (projectId) {
      const discard = ask(ortresd["internal.projectClones.discard"]({ projectId }));
      const discarded = yield* discard.pipe(
        Effect.catchTags({
          RpcClientError: (cause) =>
            Effect.logWarning(
              "ortresd did not answer for a deleted project's clone; asking again",
              {
                cause,
              },
            ).pipe(
              Effect.andThen(
                discard.pipe(
                  Effect.retry(Schedule.spaced(DISCARD_AGAIN_AFTER)),
                  Effect.ignoreCause({ log: true }),
                  Effect.forkIn(scope),
                ),
              ),
              Effect.as(Option.some(null)),
            ),
        }),
      );
      if (Option.isNone(discarded)) yield* own.discard(projectId);
    }),
    get: Effect.fn("OrtresdProjectClones.get")(function* (projectId) {
      const clone = yield* get(projectId);
      return Option.isSome(clone) ? clone.value : yield* own.get(projectId);
    }),
    stream: ortresd["internal.projectClones.subscribe"]().pipe(
      Stream.catchCause((cause) =>
        OrtresdInternal.isDeferral(cause) ? own.stream : Stream.die(Cause.squash(cause)),
      ),
    ),
  });
});

/** @public */
export const layerTrackerProxy = Layer.effect(ProjectCloneTracker.ProjectCloneTracker, makeTracker);

/** The clones in ortresd when it started this server, and here otherwise. */
export const layerTracker = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => ProjectCloneTracker.layer,
      onSome: () => layerTrackerProxy.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
    }),
  ),
);

import { CommandId, ProjectId } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as ProjectEnrichmentService from "../project/ProjectEnrichmentService.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as RepositoryIdentityResolver from "../project/RepositoryIdentityResolver.ts";
import * as VcsStatusBroadcaster from "../vcs/VcsStatusBroadcaster.ts";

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
            Effect.catchTag("ProjectConflictError", (error) =>
              Effect.succeed<CloneProjectCreated>({
                status: "conflict",
                conflictingProjectId: error.conflictingProjectId,
              }),
            ),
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

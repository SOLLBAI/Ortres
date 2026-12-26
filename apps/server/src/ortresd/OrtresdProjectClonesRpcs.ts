import {
  OrchestrationDispatchCommandError,
  ProjectCloneListEvent,
  ProjectCloneSnapshot,
  ProjectCloneStartInput,
  ProjectCloneStartResult,
  ProjectId,
  SourceControlRepositoryError,
  SourceControlRepositoryInfo,
} from "@ortres/contracts";
import * as Schema from "effect/Schema";
import * as Struct from "effect/Struct";
import { Rpc, RpcGroup } from "effect/rpc";

const OfProject = Schema.Struct({ projectId: ProjectId });

/** `SourceControlRepositoryService.prepareClone`'s answer. */
const PreparedClone = Schema.Struct({
  destinationPath: Schema.String,
  remoteUrl: Schema.String,
  /** What git is given; may carry credentials. */
  cloneUrl: Schema.RedactedFromValue(Schema.String),
  repository: Schema.NullOr(SourceControlRepositoryInfo),
});

/** The project clones, which run in ortresd: see `layerTracker` in OrtresdProjectClones.ts. */
export class OrtresdProjectClonesRpcs extends RpcGroup.make(
  Rpc.make("internal.projectClones.start", {
    payload: Schema.Struct({
      // Without the URL, which can carry credentials too and is in `prepared`.
      input: ProjectCloneStartInput.mapFields(Struct.omit(["remoteUrl"])),
      prepared: PreparedClone,
    }),
    success: ProjectCloneStartResult,
    error: Schema.Union([SourceControlRepositoryError, OrchestrationDispatchCommandError]),
  }),
  Rpc.make("internal.projectClones.cancel", { payload: OfProject, success: Schema.Boolean }),
  Rpc.make("internal.projectClones.retry", {
    payload: OfProject,
    success: Schema.Boolean,
    error: SourceControlRepositoryError,
  }),
  Rpc.make("internal.projectClones.discard", { payload: OfProject, success: Schema.Null }),
  Rpc.make("internal.projectClones.get", {
    payload: OfProject,
    success: Schema.NullOr(ProjectCloneSnapshot),
  }),
  Rpc.make("internal.projectClones.subscribe", { success: ProjectCloneListEvent, stream: true }),
) {}

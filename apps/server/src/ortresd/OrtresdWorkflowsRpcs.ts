import {
  WorkflowCounts,
  WorkflowDefinitionChangeResult,
  WorkflowDefinitionFiles,
  WorkflowRunsSnapshot,
} from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

/** The workflows ortresd serves: see OrtresdWorkflows.ts. */
export class OrtresdWorkflowsRpcs extends RpcGroup.make(
  // Makes ortresd the one `Workflows` of this server. It defers when the database is Node's.
  Rpc.make("internal.workflows.activate", {
    payload: {
      target: Schema.String,
      enabled: Schema.Boolean,
      threadsOwner: Schema.Literals(["node", "ortresd"]),
    },
    success: Schema.Null,
  }),
  Rpc.make("internal.workflows.turn", {
    payload: { enabled: Schema.Boolean },
    success: Schema.Null,
  }),
  // Runs that this server's engine wrote.
  Rpc.make("internal.workflows.changed", {
    payload: { runIds: Schema.Array(Schema.String) },
    success: Schema.Null,
  }),
  // A call of `Workflows`: `{value}`, or `{error}` with the fields of its tagged error.
  Rpc.make("internal.workflows.call", {
    payload: { method: Schema.String, args: Schema.Unknown },
    success: Schema.Struct({
      value: Schema.optionalKey(Schema.Unknown),
      error: Schema.optionalKey(Schema.Unknown),
    }),
  }),
  Rpc.make("internal.workflows.definitions", { success: WorkflowDefinitionFiles }),
  Rpc.make("internal.workflows.saveDefinition", {
    payload: { name: Schema.String, source: Schema.String },
    success: WorkflowDefinitionChangeResult,
  }),
  Rpc.make("internal.workflows.deleteDefinition", {
    payload: { name: Schema.String },
    success: WorkflowDefinitionChangeResult,
  }),
  Rpc.make("internal.workflows.watch", { success: WorkflowRunsSnapshot, stream: true }),
  Rpc.make("internal.workflows.counts", { success: WorkflowCounts, stream: true }),
  // The run now and after each change of it.
  Rpc.make("internal.workflows.run", {
    payload: { runId: Schema.String },
    success: Schema.Unknown,
    stream: true,
  }),
  // What a workflow's code here asks of the engine there: see OrtresdWorkflowBodies.ts.
  Rpc.make("internal.workflows.journal", {
    payload: { pass: Schema.String, method: Schema.String, args: Schema.Unknown },
    success: Schema.Unknown,
  }),
  Rpc.make("internal.workflows.store", {
    payload: { method: Schema.String, args: Schema.Unknown },
    success: Schema.Unknown,
  }),
  Rpc.make("internal.workflows.jobDone", {
    payload: { id: Schema.String, answer: Schema.Unknown },
    success: Schema.Null,
  }),
) {}

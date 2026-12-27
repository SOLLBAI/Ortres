import {
  ProjectId,
  ScheduledTaskDeleteInput,
  ScheduledTaskDeleteResult,
  ScheduledTaskError,
  ScheduledTaskMutationResult,
  ScheduledTaskRotateWebhookTokenInput,
  ScheduledTaskRunNowInput,
  ScheduledTaskRunNowResult,
  ScheduledTaskSetEnabledInput,
  ScheduledTaskUpsertInput,
  ScheduledTaskWebhookDeliveryId,
  ThreadId,
} from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

const mutation = { success: ScheduledTaskMutationResult, error: ScheduledTaskError };
const change = { success: Schema.Null, error: ScheduledTaskError };

/** `WebhookTriggerResult` of ScheduledTaskService.ts, as ortresd answers it. */
const WebhookResult = Schema.Union([
  Schema.Struct({
    _tag: Schema.Literal("accepted"),
    deliveryId: ScheduledTaskWebhookDeliveryId,
    outcome: Schema.Literals(["accepted", "duplicate", "coalesced", "prompt_too_long", "filtered"]),
  }),
  Schema.Struct({
    _tag: Schema.Literal("rate_limited"),
    outcome: Schema.Literals(["rate_limited", "queue_full"]),
  }),
  Schema.Struct({ _tag: Schema.Literal("not_found") }),
  Schema.Struct({ _tag: Schema.Literal("rejected_signature") }),
  Schema.Struct({ _tag: Schema.Literal("disabled") }),
  Schema.Struct({ _tag: Schema.Literal("blocked_by_policy") }),
  Schema.Struct({ _tag: Schema.Literal("expired") }),
]);

/** The scheduled tasks ortresd runs and writes: see OrtresdScheduledTasks.ts. */
export class OrtresdScheduledTasksRpcs extends RpcGroup.make(
  // Makes ortresd the scheduler and writer. It defers when the database is this server's.
  Rpc.make("internal.scheduledTasks.activate", {
    payload: { policy: Schema.Unknown },
    success: Schema.Null,
  }),
  // One value once subscribed, then one after each change.
  Rpc.make("internal.scheduledTasks.streamChanges", { success: Schema.Null, stream: true }),
  Rpc.make("internal.scheduledTasks.upsert", { payload: ScheduledTaskUpsertInput, ...mutation }),
  Rpc.make("internal.scheduledTasks.setEnabled", {
    payload: ScheduledTaskSetEnabledInput,
    ...mutation,
  }),
  Rpc.make("internal.scheduledTasks.delete", {
    payload: ScheduledTaskDeleteInput,
    success: ScheduledTaskDeleteResult,
    error: ScheduledTaskError,
  }),
  Rpc.make("internal.scheduledTasks.deleteForThread", {
    payload: { threadId: ThreadId },
    ...change,
  }),
  Rpc.make("internal.scheduledTasks.moveThreadTasks", {
    payload: { threadIds: Schema.Array(ThreadId), projectId: ProjectId },
    ...change,
  }),
  Rpc.make("internal.scheduledTasks.runNow", {
    payload: ScheduledTaskRunNowInput,
    success: Schema.Struct({
      ...ScheduledTaskRunNowResult.fields,
      threadId: Schema.NullOr(ThreadId),
    }),
    error: ScheduledTaskError,
  }),
  Rpc.make("internal.scheduledTasks.rotateWebhookToken", {
    payload: ScheduledTaskRotateWebhookTokenInput,
    ...mutation,
  }),
  Rpc.make("internal.scheduledTasks.triggerWebhook", {
    // Holds the URL token: never log it.
    payload: {
      hookId: Schema.String,
      token: Schema.String,
      method: Schema.String,
      path: Schema.String,
      query: Schema.String,
      headers: Schema.Record(Schema.String, Schema.String),
      body: Schema.Uint8ArrayFromBase64Url,
      bodyText: Schema.String,
      relayDeliveryId: Schema.optionalKey(Schema.String),
      receivedAt: Schema.optionalKey(Schema.String),
    },
    success: WebhookResult,
    error: ScheduledTaskError,
  }),
) {}

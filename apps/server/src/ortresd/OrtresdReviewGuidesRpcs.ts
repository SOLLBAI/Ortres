import {
  PullRequestOperationError,
  PullRequestRef,
  PullRequestReviewGuideResult,
  PullRequestUnavailableError,
} from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

const error = Schema.Union([PullRequestUnavailableError, PullRequestOperationError]);

/** The review guides ortresd writes and keeps: see OrtresdReviewGuides.ts. */
export class OrtresdReviewGuidesRpcs extends RpcGroup.make(
  Rpc.make("internal.reviewGuides.get", {
    payload: PullRequestRef,
    success: PullRequestReviewGuideResult,
    error,
  }),
  Rpc.make("internal.reviewGuides.generate", {
    payload: PullRequestRef,
    success: Schema.Struct({ ...PullRequestReviewGuideResult.fields, started: Schema.Boolean }),
    error,
  }),
) {}

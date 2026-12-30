import {
  type WorkflowCounts,
  WorkflowRun,
  type WorkflowRunReference,
  WorkflowRunStatus,
  WorkflowStep,
} from "@ortres/contracts";
import { splitsSurrogatePair } from "@ortres/shared/assistantCitations";
import * as Context from "effect/Context";
import type * as Effect from "effect/Effect";
import type * as PubSub from "effect/PubSub";
import type * as Schema from "effect/Schema";

export { WorkflowRun, WorkflowRunStatus, WorkflowStep };

/** Where a signal goes: one wait of one run, or whichever run of a workflow waits on a channel. */
export type SignalAddress =
  | { readonly runId: string; readonly wait: string }
  | { readonly workflow: string; readonly channel: string };

/** The run that invoked another, and the wait in it that hears how the other ended. */
export interface RunParent {
  readonly runId: string;
  readonly wait: string;
}

/** A run as lists show it: everything but what it was started with, which can be a whole payload. */
export interface RunSummaryRow {
  readonly run_id: string;
  readonly workflow: string;
  readonly idempotency_key: string;
  readonly version: number | bigint;
  readonly engine_tag: string;
  readonly title: string;
  /** The run's tags, as a JSON list of text. */
  readonly tags_json: string;
  readonly status: WorkflowRunStatus;
  readonly detail: string | null;
  readonly result_json: string | null;
  readonly parent_run_id: string | null;
  readonly parent_wait: string | null;
  readonly pauses: number | bigint;
  /** Paused until a person resumes it, whatever the workflow's `resumeAfter` says. */
  readonly held: number | bigint;
  readonly started_at: string;
  readonly updated_at: string;
  readonly ended_at: string | null;
}
export interface RunRow extends RunSummaryRow {
  readonly input_json: string | null;
}
export interface StepRow {
  readonly name: string;
  readonly kind: WorkflowStep["kind"];
  readonly status: WorkflowStep["status"];
  readonly attempts: number | bigint;
  readonly detail: string | null;
  readonly thread_id: string | null;
  readonly environment_id: string | null;
  readonly result_json: string | null;
  readonly said: string | null;
  readonly started_at: string;
  readonly ended_at: string | null;
}
export interface WaitRow {
  readonly run_id: string;
  readonly name: string;
  readonly token: string;
  readonly schema_json: string;
  readonly request_json: string | null;
  readonly watch_json: string | null;
  readonly deadline: string | null;
  readonly opened_at: string;
  /** What it was woken with, once it has been. */
  readonly woke_json: string | null;
}

/** Something a run touched, as the one that touched it knows it. */
export interface ReferenceInput {
  readonly kind: string;
  readonly key: string;
  readonly address: Schema.Json;
  /** Empty when the toucher does not know it; a title already kept stays. */
  readonly title: string;
  readonly url?: string | null | undefined;
  readonly state?: string | null | undefined;
}
// Rows keep JSON as text. Everything stored was a JSON value when it was written.
export const jsonText = (value: Schema.Json): string => JSON.stringify(value);
export const jsonValue = (text: string): Schema.Json => JSON.parse(text) as Schema.Json;

const DETAIL_KEPT = 2_000;
export const detailCut = (text: string) =>
  text.length <= DETAIL_KEPT
    ? text
    : text.slice(0, splitsSurrogatePair(text, DETAIL_KEPT) ? DETAIL_KEPT - 1 : DETAIL_KEPT);

export class WorkflowStore extends Context.Service<
  WorkflowStore,
  {
    readonly changes: PubSub.PubSub<string>;
    readonly runStarted: (run: {
      readonly runId: string;
      readonly workflow: string;
      readonly version: number;
      readonly engineTag: string;
      readonly idempotencyKey: string;
      readonly input: Schema.Json;
      readonly parent?: RunParent | undefined;
    }) => Effect.Effect<void>;
    readonly runStatus: (
      runId: string,
      status: "running" | "waiting",
      detail: string | null,
    ) => Effect.Effect<void>;
    /**
     * A wait or an agent of the run is over. The run is running again, unless another it started
     * side by side is still out, which it then waits on.
     */
    readonly runResumed: (runId: string) => Effect.Effect<void>;
    /** `held` unsaid keeps what the run had: a run put back to paused is still held. */
    readonly runPaused: (runId: string, detail: string, held?: boolean) => Effect.Effect<void>;
    /**
     * A paused run is running again. With `current`, only while that is still the pause: the
     * sweep's deadline was worked out from it. False when the run was not changed.
     */
    readonly runUnpaused: (
      runId: string,
      current?: { readonly pauses: number; readonly updatedAt: string },
    ) => Effect.Effect<boolean>;
    /** The person's resume has reached the engine, so the run no longer waits for one. */
    readonly runUnheld: (runId: string) => Effect.Effect<void>;
    readonly runEnded: (
      runId: string,
      status: "completed" | "stopped" | "skipped" | "cancelled",
      detail: string | null,
      result: Schema.Json,
    ) => Effect.Effect<boolean>;
    readonly runTitle: (runId: string, title: string) => Effect.Effect<void>;
    /** The run's tags from now on, in place of any it had. */
    readonly runTags: (runId: string, tags: ReadonlyArray<string>) => Effect.Effect<void>;
    /** Marks the step running and returns how many times it has now been started. */
    readonly stepStarted: (
      runId: string,
      name: string,
      kind: WorkflowStep["kind"],
    ) => Effect.Effect<number>;
    readonly stepEnded: (
      runId: string,
      name: string,
      status: "completed" | "failed",
      detail: string | null,
    ) => Effect.Effect<void>;
    readonly waitOpened: (wait: {
      readonly runId: string;
      readonly name: string;
      readonly workflow: string;
      readonly key: string | undefined;
      readonly token: string;
      readonly schemaJson: string;
      /** What a person is asked, when this wait is a question. */
      readonly requestJson: string | null;
      /** What the engine looks at to end this wait by itself. */
      readonly watchJson: string | null;
      readonly deadline: string | null;
    }) => Effect.Effect<void>;
    readonly waitClosed: (runId: string, name: string) => Effect.Effect<void>;
    /** The wait takes signals again, under a fresh wake: what woke it was not for it. */
    readonly waitReopened: (runId: string, name: string, token: string) => Effect.Effect<void>;
    /** Takes the wait for one signal. False when another signal already has it. */
    /**
     * Claims an open wait for one wake and keeps what it is woken with. False when something else
     * already claimed it. A signal's id is recorded with the claim, so a retry never claims twice.
     */
    readonly waitSignalled: (
      runId: string,
      name: string,
      woke: Schema.Json,
      signalId?: string,
    ) => Effect.Effect<boolean>;
    /** Waits claimed a while ago whose runs are still not past them: their wake is redone. */
    readonly waitsToWake: Effect.Effect<ReadonlyArray<WaitRow>>;
    /** The run's waits that were claimed and are still open, whose wakes a resume sends. */
    readonly waitsClaimed: (runId: string) => Effect.Effect<ReadonlyArray<WaitRow>>;
    /**
     * Hands one buffered signal to one wait, or to none: the claim and the removal happen
     * together. `gone` when another wait took the signal, `claimed` when the wait was already woken.
     */
    readonly mailDeliver: (
      signalId: string,
      runId: string,
      name: string,
      woke: Schema.Json,
    ) => Effect.Effect<"delivered" | "gone" | "claimed">;
    /** Runs that were not ended while the run that invoked them was cancelled. */
    readonly orphans: Effect.Effect<ReadonlyArray<RunRow>>;
    /** Runs ended before `before`, with no step still going, whose engine journal is still kept. */
    readonly prunable: (
      before: string,
      limit: number,
    ) => Effect.Effect<ReadonlyArray<{ readonly run_id: string; readonly engine_tag: string }>>;
    readonly enginePruned: (runId: string) => Effect.Effect<void>;
    /**
     * Deletes up to `limit` skipped top-level runs per call past each workflow's latest `kept`, once
     * their engine journal is gone, with their steps. A run that invoked others is kept.
     */
    readonly pruneSkipped: (kept: number, limit: number) => Effect.Effect<number>;
    /** Every run in this state, however many: the sweep must not miss old ones past a page. */
    readonly everyRun: (
      status: "running" | "waiting" | "paused",
    ) => Effect.Effect<ReadonlyArray<RunRow>>;
    /** What each run that has not ended is a run of, with no limit. */
    readonly unfinished: Effect.Effect<
      ReadonlyArray<{ readonly workflow: string; readonly version: number }>
    >;
    /** Whether a signal with this id already woke a wait. */
    readonly signalSeen: (signalId: string) => Effect.Effect<boolean>;
    /** Counts one more arrival at `name` in this run and returns the count. */
    readonly mark: (runId: string, name: string) => Effect.Effect<number>;
    /** The runs this one invoked that have not ended. */
    readonly children: (runId: string) => Effect.Effect<ReadonlyArray<RunRow>>;
    /** The steps a cancelled run left in flight are over: nothing will end them. */
    readonly stepsCancelled: (runId: string, except: string) => Effect.Effect<void>;
    /** Cancelled runs whose `onEnd` has not completed and may still be tried, with its tries. */
    readonly runsToEnd: (
      step: string,
      tries: number,
    ) => Effect.Effect<
      ReadonlyArray<
        RunRow & {
          readonly end_attempts: number | bigint | null;
          readonly end_ended_at: string | null;
        }
      >
    >;
    /** Cancelled runs with a step other than `except` still going: their cancel was cut short. */
    readonly cancelsCutShort: (except: string) => Effect.Effect<ReadonlyArray<RunRow>>;
    /** Ended runs whose parent still waits to hear of it. */
    readonly untold: Effect.Effect<ReadonlyArray<RunRow>>;
    readonly stepThread: (
      runId: string,
      name: string,
      threadId: string,
      environment: string | null,
      turnId: string,
    ) => Effect.Effect<void>;
    /** The threads of agent steps still running in this run, with each step's own turn. */
    readonly runningThreads: (runId: string) => Effect.Effect<
      ReadonlyArray<{
        readonly threadId: string;
        readonly environment?: string;
        readonly turnId?: string;
      }>
    >;
    readonly waitAt: (address: SignalAddress) => Effect.Effect<WaitRow | undefined>;
    /** Every open wait on `key`, in one workflow or in all of them. */
    readonly waitsOn: (
      key: string,
      workflow: string | undefined,
    ) => Effect.Effect<ReadonlyArray<WaitRow>>;
    readonly waitsPastDeadline: Effect.Effect<ReadonlyArray<WaitRow>>;
    readonly requests: Effect.Effect<ReadonlyArray<WaitRow>>;
    /** Open waits the engine ends by looking at something. */
    readonly watches: Effect.Effect<ReadonlyArray<WaitRow>>;
    /** The thread of the run's latest agent step, if it has had one. */
    readonly latestThread: (
      runId: string,
    ) => Effect.Effect<{ readonly threadId: string; readonly environmentId: string | null } | null>;
    readonly counts: Effect.Effect<WorkflowCounts>;
    /** Keep what a step produced for a person to read. A large value is kept as its start. */
    readonly stepResult: (
      runId: string,
      name: string,
      value: Schema.Json,
      /** What an agent said in closing, when its result is data and not that reply. */
      said?: string,
    ) => Effect.Effect<void>;
    /** Say something about a step that is under way, such as when its sleep ends. */
    readonly stepDetail: (runId: string, name: string, detail: string) => Effect.Effect<void>;
    readonly mailPut: (mail: {
      readonly signalId: string;
      readonly address: SignalAddress;
      readonly valueJson: string;
      readonly expiresAt: string;
    }) => Effect.Effect<void>;
    /** The oldest signal kept for any of these addresses, but `passed`. It stays until `mailDelete`. */
    readonly mailNext: (
      addresses: ReadonlyArray<SignalAddress>,
      passed?: ReadonlySet<string>,
    ) => Effect.Effect<
      | {
          readonly signalId: string;
          readonly valueJson: string;
          readonly address: SignalAddress;
        }
      | undefined
    >;
    readonly mailDelete: (signalId: string) => Effect.Effect<void>;
    readonly mailExpire: Effect.Effect<void>;
    readonly run: (runId: string) => Effect.Effect<RunRow | undefined>;
    /** The run a workflow was started as under `key`, of whichever version. */
    readonly runByKey: (workflow: string, key: string) => Effect.Effect<RunRow | undefined>;
    readonly runs: (
      status: WorkflowRunStatus | undefined,
    ) => Effect.Effect<ReadonlyArray<RunSummaryRow>>;
    /** Runs by what they are a run of and what they were started as, newest first. */
    readonly runsWhere: (filter: {
      readonly workflow?: string | undefined;
      readonly status?: WorkflowRunStatus | undefined;
      readonly keyPrefix?: string | undefined;
      /** Runs with an open question of this kind. */
      readonly kind?: string | undefined;
      /** Runs tagged with this. */
      readonly tag?: string | undefined;
    }) => Effect.Effect<ReadonlyArray<RunSummaryRow>>;
    readonly triggerNext: (triggerId: string) => Effect.Effect<string | undefined>;
    readonly triggerSet: (triggerId: string, nextAt: string) => Effect.Effect<void>;
    /** Forgets every trigger but these, so one that comes back starts over. */
    readonly triggersKeep: (triggerIds: ReadonlyArray<string>) => Effect.Effect<void>;
    /** The hook's token: the one kept for it, or `fresh` from now on. */
    readonly hookToken: (hookId: string, fresh: string) => Effect.Effect<string>;
    readonly steps: (runId: string) => Effect.Effect<ReadonlyArray<StepRow>>;
    /**
     * Keep that the run touched something: from a step, or with no step from what started it. A
     * later touch of the same thing keeps what it knows that is new and adds its step.
     */
    readonly referenceNoted: (
      runId: string,
      step: string | null,
      reference: ReferenceInput,
    ) => Effect.Effect<void>;
    /** What the run touched, in the order it first did. */
    readonly references: (runId: string) => Effect.Effect<ReadonlyArray<WorkflowRunReference>>;
  }
>()("ortres/jsHelper/workflows/WorkflowStore") {}

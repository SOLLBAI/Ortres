// Grades a workflow file the way the server would use it: loaded by the real loader, its code run
// by the real helper an ortresd starts, and driven with stand-ins for ortresd and for agents.
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Effect from "effect/Effect";
import type * as Option from "effect/Option";

import { loadDefinitions } from "../../apps/server/src/jsHelper/workflows/definitionModule.ts";
import type { WorkflowDefinition } from "../../apps/server/src/jsHelper/workflows/workflow.ts";
import type * as Workflows from "../../apps/server/src/jsHelper/workflows/Workflows.ts";
import type { WorkflowRunStatus } from "../../apps/server/src/jsHelper/workflows/WorkflowStore.ts";
import { type Agent, type AgentTurnInput, database, type Run, serve } from "./ortresd.ts";

export type { AgentTurnInput };
type Server = Effect.Success<ReturnType<typeof serve>>;

/**
 * One server holding the file's workflows. Each `server` call is one lifetime of it: the file
 * loaded afresh and a new engine on the same database, as after a restart.
 */
export interface World {
  readonly definitions: ReadonlyArray<WorkflowDefinition>;
  /** Every agent turn the workflows asked for, in order. */
  readonly turns: ReadonlyArray<AgentTurnInput>;
  readonly server: <A>(
    use: (workflows: Server) => Effect.Effect<A, Workflows.WorkflowError>,
  ) => Effect.Effect<A, Workflows.WorkflowError>;
  /** The run once it is in one of these states, or nothing after ten seconds. */
  readonly reaches: (
    workflows: Server,
    runId: string,
    ...statuses: ReadonlyArray<WorkflowRunStatus>
  ) => Effect.Effect<Option.Option<Pick<Run, "status" | "detail" | "result">>>;
  /** The name of the question the run asks a person, or nothing after ten seconds. */
  readonly asks: (workflows: Server, runId: string) => Effect.Effect<Option.Option<string>>;
}

export interface Case {
  readonly id: string;
  readonly source: string;
  /** What the model is asked to write. */
  readonly task: string;
  /** What a fake agent answers. Each scenario of the case sets its own. */
  readonly scenarios: ReadonlyArray<{
    readonly name: string;
    readonly agent: (turn: AgentTurnInput) => ReturnType<Agent>;
    /** The problems found. None is a pass. */
    readonly check: (world: World) => Effect.Effect<ReadonlyArray<string>, Workflows.WorkflowError>;
  }>;
}

const world = (
  file: string,
  definitions: ReadonlyArray<WorkflowDefinition>,
  agent: Agent,
): World => {
  const db = database();
  return {
    definitions,
    turns: db.turns,
    server: (use) => serve(file, definitions, db, agent).pipe(Effect.flatMap(use), Effect.scoped),
    reaches: (workflows, runId, ...statuses) => workflows.reaches(runId, statuses),
    asks: (workflows, runId) => workflows.asks(runId),
  };
};

const problemsWith = Effect.fn("gradeWorkflow.problemsWith")(function* (file: string, entry: Case) {
  const loaded = yield* Effect.result(loadDefinitions(file));
  if (loaded._tag === "Failure") {
    return [`The file does not load: ${String(loaded.failure.cause)}`];
  }
  const problems: Array<string> = [];
  for (const scenario of entry.scenarios) {
    const found = yield* scenario.check(world(file, loaded.success, scenario.agent)).pipe(
      Effect.catch((error) => Effect.succeed([error.message])),
      Effect.catchDefect((defect) => Effect.succeed([`It crashed: ${String(defect)}`])),
    );
    problems.push(...found.map((problem) => `${scenario.name}: ${problem}`));
  }
  return problems;
});

/** The problems with the workflow file at `file` as an answer to `entry`. None is a pass. */
export const grade = (file: string, entry: Case): Promise<ReadonlyArray<string>> =>
  Effect.runPromise(Effect.provide(problemsWith(file, entry), NodeServices.layer));

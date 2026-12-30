/**
 * T3's text and code, asked of `ortresd model-text`: one process for a run. What is fixed for a run
 * is asked when it opens, so building requests stays synchronous.
 */
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Scope from "effect/Scope";

import { openOrtresd, type Ortresd, ortresdPath } from "../shared/ortresd.ts";

export const MCP_TOOL_PROFILES = ["full", "lean"] as const;
export type McpToolProfile = (typeof MCP_TOOL_PROFILES)[number];

/** The models the eval names; T3's Claude options for them are fixed for a run. */
export const MODEL_IDS = [
  "claude-sonnet-5-5",
  "claude-opus-5-5",
  "gpt-6.1-sol",
  "gpt-6-astra",
  "gpt-6-luna",
] as const;

interface ClaudeText {
  /** What T3 appends to Claude Code's system prompt. */
  readonly append: string;
  /** What T3's SubagentStart hook gives a native subagent; empty when T3 has none. */
  readonly subagentContext: string;
}

export interface T3Text {
  readonly orchestrationInstructions: string;
  readonly pullRequestLinkingInstructions: string;
  readonly childPullRequestReportNext: string;
  readonly claude: (model: string, device: boolean, browser: boolean) => ClaudeText;
  readonly inProfile: (name: string, profile: McpToolProfile) => boolean;
}

let connected: { readonly ortresd: Ortresd; readonly text: T3Text } | undefined;

const current = () => {
  if (connected === undefined) throw new Error("Connect to ortresd first (connectT3).");
  return connected;
};

export const t3Text = () => current().text;

/** One production function of ortresd, answering with `A`. */
export const askT3 = <A>(
  op: string,
  input: unknown,
  answers?: (method: string, payload: unknown) => Effect.Effect<unknown, unknown>,
) =>
  Effect.suspend(() => current().ortresd.ask(op, input, answers)).pipe(
    Effect.map((result) => result as A),
    Effect.orDie,
  );

/** The calling thread's shell, as ortresd reads it: live on `providerInstanceId`, mid-run. */
export const liveThreadShell = (id: string, providerInstanceId: string) => ({
  id,
  providerInstanceId,
  runtimeMode: "full-access",
  interactionMode: "default",
  lineage: { rootThreadId: id, parentThreadId: null, relationshipToParent: null },
  activeRunId: "run:mcp-test",
  status: "running",
  archivedAt: null,
  deletedAt: null,
});

const claudeKey = (model: string, device: boolean, browser: boolean) =>
  `${model}:${device}:${browser}`;

const loadText = Effect.fnUntraced(function* (ortresd: Ortresd, names: ReadonlyArray<string>) {
  const ask = <A>(op: string, input: unknown) =>
    ortresd.ask(op, input).pipe(Effect.map((result) => result as A));
  const claude = new Map<string, ClaudeText>();
  for (const model of MODEL_IDS) {
    for (const device of [true, false]) {
      for (const browser of [true, false]) {
        const options = yield* ask<{
          readonly systemPrompt?: { readonly type?: string; readonly append?: string };
          readonly subagentStartContext?: string | null;
        }>("claudeQueryOptions", {
          model,
          resume: false,
          mcpServers: { "t3-code": { type: "http", url: "http://127.0.0.1/mcp" } },
          deviceToolsAvailable: device,
          browserToolsAvailable: browser,
        });
        const { systemPrompt } = options;
        if (systemPrompt?.type !== "preset" || !systemPrompt.append) {
          return yield* Effect.die(new Error("T3 no longer appends text to a preset prompt."));
        }
        claude.set(claudeKey(model, device, browser), {
          append: systemPrompt.append,
          subagentContext: options.subagentStartContext ?? "",
        });
      }
    }
  }
  const lean = new Set(
    yield* ask<ReadonlyArray<string>>("toolsForMcpProfile", { names, profile: "lean" }),
  );
  return {
    orchestrationInstructions: (yield* ask<{
      readonly T3_CODE_ORCHESTRATION_INSTRUCTIONS: string;
    }>("orchestrationInstructions", {})).T3_CODE_ORCHESTRATION_INSTRUCTIONS,
    pullRequestLinkingInstructions: yield* ask<string>("pullRequestLinkingInstructions", {}),
    childPullRequestReportNext: yield* ask<string>("childPullRequestReportNext", {}),
    claude: (model, device, browser) => {
      const text = claude.get(claudeKey(model, device, browser));
      if (text === undefined) throw new Error(`No Claude text was asked for ${model}.`);
      return text;
    },
    inProfile: (name, profile) => profile === "full" || lean.has(name),
  } satisfies T3Text;
});

/** Starts ortresd for the enclosing scope. `toolNames` are the bare names profiles choose from. */
export const connectT3 = (toolNames: ReadonlyArray<string>) =>
  Effect.acquireRelease(
    Effect.gen(function* () {
      const ortresd = yield* openOrtresd();
      connected = { ortresd, text: yield* loadText(ortresd, toolNames) };
    }),
    () => Effect.sync(() => (connected = undefined)),
  );

/** For a test file: `beforeAll(t3.open)`, `afterAll(t3.close)`. Both do nothing without ortresd. */
export const testT3 = (toolNames: ReadonlyArray<string>) => {
  const scope = Scope.makeUnsafe();
  return {
    available: ortresdPath() !== undefined,
    open: () =>
      ortresdPath() === undefined
        ? Promise.resolve()
        : Effect.runPromise(Scope.provide(connectT3(toolNames), scope)),
    close: () => Effect.runPromise(Scope.close(scope, Exit.void)),
  };
};

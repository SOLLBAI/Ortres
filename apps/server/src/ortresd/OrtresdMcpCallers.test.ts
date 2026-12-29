import { assert, it } from "@effect/vitest";
import { EnvironmentId, ProviderInstanceId, ThreadId } from "@ortres/contracts";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";

import type { McpInvocationScope } from "../mcp/McpInvocationContext.ts";
import * as OrtresdMcpCallers from "./OrtresdMcpCallers.ts";

const agent: McpInvocationScope = {
  environmentId: EnvironmentId.make("environment-1"),
  capabilities: new Set(["orchestration", "team-member"]),
  issuedAt: 5,
  requestNamespace: "session-1",
  thread: {
    threadId: ThreadId.make("thread-1"),
    providerSessionId: "session-1",
    providerInstanceId: ProviderInstanceId.make("replay"),
    subagent: true,
  },
  client: undefined,
  linkedEnvironments: false,
  workflows: true,
  origin: "https://tunnel.example",
  forge: false,
};
const peer: McpInvocationScope = {
  environmentId: EnvironmentId.make("environment-1"),
  capabilities: new Set(["orchestration"]),
  issuedAt: 6,
  requestNamespace: "client:session-2",
  thread: undefined,
  client: {
    sessionId: "session-2",
    label: "Other Mac",
    access: "auto",
    linked: true,
    linkExpiresAt: DateTime.makeUnsafe("2100-01-01T00:00:00.000Z"),
    narrowedTo: { runtimeMode: "approval-required", interactionMode: "plan" },
  },
  runtimeModeCeiling: "auto",
};

const answerOf = (value: unknown): unknown => JSON.parse(JSON.stringify(value));

it.effect("tells ortresd who a request comes from, and nothing of one it refuses", () =>
  Effect.gen(function* () {
    const callers = yield* OrtresdMcpCallers.OrtresdMcpCallers;
    const asked: Array<ReadonlyArray<string | undefined>> = [];
    yield* callers.register(({ method, headers }) =>
      Effect.sync(() => {
        asked.push([method, headers.host, headers["t3-mode-limit"]]);
        return { "Bearer agent": agent, "Bearer peer": peer }[headers.authorization ?? ""];
      }),
    );
    const { mcpCaller } = yield* OrtresdMcpCallers.makeHandlers;
    const ask = (authorization: string) =>
      mcpCaller({
        method: "POST",
        headers: { authorization, host: "tunnel.example", "t3-mode-limit": "auto/default" },
      });

    assert.deepStrictEqual(answerOf(yield* ask("Bearer agent")), {
      environmentId: "environment-1",
      capabilities: ["orchestration", "team-member"],
      issuedAt: 5,
      requestNamespace: "session-1",
      thread: {
        threadId: "thread-1",
        providerSessionId: "session-1",
        providerInstanceId: "replay",
        subagent: true,
      },
      linkedEnvironments: false,
      workflows: true,
      origin: "https://tunnel.example",
      forge: false,
    });
    assert.deepStrictEqual(answerOf(yield* ask("Bearer peer")), {
      environmentId: "environment-1",
      capabilities: ["orchestration"],
      issuedAt: 6,
      requestNamespace: "client:session-2",
      client: {
        sessionId: "session-2",
        label: "Other Mac",
        access: "auto",
        linked: true,
        linkExpiresAt: 4_102_444_800_000,
        narrowedTo: { runtimeMode: "approval-required", interactionMode: "plan" },
      },
      runtimeModeCeiling: "auto",
    });
    assert.isNull(yield* ask("Bearer other"));
    assert.deepStrictEqual(asked[0], ["POST", "tunnel.example", "auto/default"]);
  }).pipe(Effect.provide(OrtresdMcpCallers.layer)),
);

it.effect("does not answer before /mcp is served", () =>
  Effect.gen(function* () {
    const { mcpCaller } = yield* OrtresdMcpCallers.makeHandlers;
    const exit = yield* Effect.exit(mcpCaller({ method: "POST", headers: {} }));
    assert.isTrue(exit._tag === "Failure");
  }).pipe(Effect.provide(OrtresdMcpCallers.layer)),
);

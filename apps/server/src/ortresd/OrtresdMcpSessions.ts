import type { ThreadId } from "@ortres/contracts";
import * as McpProviderSessions from "@ortres/provider-core/server/McpProviderSessions";
import type { HtmlRenderReference } from "@ortres/shared/htmlRender";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";

import { layerByOwner } from "../orchestration-v2/ThreadsOwner.ts";
import * as OrtresdAcpSessions from "./OrtresdAcpSessions.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/** A tool's answer to its agent waits for these calls. */
const TELL_TIMEOUT = "2 seconds";

const dies = (what: string) => () =>
  Effect.die(
    `McpProviderSessions.${what} was called in this server, but ortresd runs the agent sessions`,
  );

const wellFormed = (reference: HtmlRenderReference) => ({
  ...reference,
  title: reference.title.toWellFormed(),
});

const make = Effect.gen(function* () {
  const client = yield* OrtresdInternal.OrtresdInternal;

  const tell = <A, E>(threadId: ThreadId, action: string, send: Effect.Effect<A, E>) =>
    send.pipe(
      Effect.timeoutOption(TELL_TIMEOUT),
      Effect.tap((answer) =>
        Option.isSome(answer)
          ? Effect.void
          : Effect.logWarning("ortresd did not take what an agent's tool did in time", {
              action,
              threadId,
            }),
      ),
      Effect.catchCause((cause) =>
        Cause.hasInterruptsOnly(cause)
          ? Effect.interrupt
          : // The cause of a payload that does not fit can quote it.
            Effect.logWarning("ortresd failed to take what an agent's tool did", {
              action,
              threadId,
            }).pipe(Effect.as(Option.none<A>())),
      ),
    );

  return McpProviderSessions.McpProviderSessions.of({
    // Only the process that runs a thread's agent does these.
    set: dies("set"),
    read: dies("read"),
    clear: dies("clear"),
    takeToolResult: dies("takeToolResult"),
    clearToolResults: dies("clearToolResults"),
    recordHtmlRender: Effect.fn("OrtresdMcpSessions.recordHtmlRender")(
      function* (threadId, input, reference) {
        yield* tell(
          threadId,
          "recordHtmlRender",
          Effect.suspend(() =>
            client["internal.mcpSessions.recordHtmlRender"]({
              threadId,
              html: input.html.toWellFormed(),
              ...(input.path === undefined ? {} : { path: input.path.toWellFormed() }),
              title: input.title.toWellFormed(),
              height: input.height,
              reference: wellFormed(reference),
            }),
          ),
        );
      },
    ),
    takeHtmlRender: Effect.fn("OrtresdMcpSessions.takeHtmlRender")(
      function* (threadId, _input, reported) {
        if (reported === undefined) return yield* dies("takeHtmlRender without a reference")();
        const taken = yield* tell(
          threadId,
          "takeHtmlRender",
          client["internal.mcpSessions.takeHtmlRender"]({
            threadId,
            reference: wellFormed(reported),
          }),
        );
        return Option.getOrElse(taken, () => false) ? reported : undefined;
      },
    ),
    toolResultEpoch: Effect.fn("OrtresdMcpSessions.toolResultEpoch")(function* (threadId) {
      const epoch = yield* tell(
        threadId,
        "toolResultEpoch",
        client["internal.mcpSessions.toolResultEpoch"]({ threadId }),
      );
      // No turn has this epoch, so the result is dropped rather than shown on a later turn.
      return Option.getOrElse(epoch, () => Number.MAX_SAFE_INTEGER);
    }),
    recordToolResult: Effect.fn("OrtresdMcpSessions.recordToolResult")(
      function* (threadId, toolName, input, output, options) {
        yield* tell(
          threadId,
          "recordToolResult",
          Effect.suspend(() =>
            client["internal.mcpSessions.recordToolResult"]({
              threadId,
              toolName,
              input: OrtresdAcpSessions.wireJson(input),
              output: OrtresdAcpSessions.wireJson(output),
              ...(options?.providerSessionId === undefined
                ? {}
                : { providerSessionId: options.providerSessionId }),
              ...(options?.epoch === undefined ? {} : { epoch: options.epoch }),
            }),
          ),
        );
      },
    ),
  });
});

/** Needs a connection to ortresd, which runs the sessions. */
export const layerTell = Layer.effect(McpProviderSessions.McpProviderSessions, make);

/**
 * The sessions of the agents this server runs. Once ortresd runs the threads the sessions are
 * there, and this server only tells it what the tools of `/mcp` did.
 */
export const layer = layerByOwner(
  OrtresdAcpSessions.layerMcpProviderSessions,
  layerTell.pipe(
    Layer.provide(OrtresdInternal.layerFromConfig),
    // The ACP Registry driver still signs its agents in through the host beside the store.
    Layer.provideMerge(OrtresdAcpSessions.layerMcpProviderSessions),
  ),
);

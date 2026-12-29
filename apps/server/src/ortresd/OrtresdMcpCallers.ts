import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import { Headers, HttpServerRequest } from "effect/http";

import type * as McpInvocationContext from "../mcp/McpInvocationContext.ts";

/** Who the request comes from; undefined when `/mcp` would refuse it. */
type Admit = (
  request: HttpServerRequest.HttpServerRequest,
) => Effect.Effect<McpInvocationContext.McpInvocationScope | undefined>;

/**
 * The credentials of `/mcp` are read above `layerVcs`, where ortresd's requests are served.
 * `layerVcs` provides this service empty and the `/mcp` middleware fills it.
 */
export class OrtresdMcpCallers extends Context.Service<
  OrtresdMcpCallers,
  {
    readonly register: (admit: Admit) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly admit: Admit;
  }
>()("ortres/ortresd/OrtresdMcpCallers") {}

export const layer = Layer.sync(OrtresdMcpCallers, () => {
  let registered: Admit | null = null;
  return {
    register: Effect.fn("OrtresdMcpCallers.register")(function* (admit: Admit) {
      yield* Effect.sync(() => {
        registered = admit;
      });
    }),
    admit: Effect.fn("OrtresdMcpCallers.admit")(function* (request) {
      if (registered === null) return yield* Effect.die("The MCP callers are not registered yet");
      return yield* registered(request);
    }),
  };
});

const decodeRequest = Schema.decodeUnknownEffect(
  Schema.Struct({
    method: Schema.String,
    headers: Schema.Record(Schema.String, Schema.String),
  }),
);

/** An answer with an `undefined` in it cannot be encoded, and ortresd would wait for it in vain. */
const present = (fields: object) =>
  Object.fromEntries(Object.entries(fields).filter(([, value]) => value !== undefined));

/** ortresd answers some `/mcp` requests itself. Whose they are is still decided here. */
export const makeHandlers = Effect.gen(function* () {
  const callers = yield* OrtresdMcpCallers;
  return {
    mcpCaller: Effect.fn("OrtresdMcpCallers.mcpCaller")(function* (payload: unknown) {
      const { method, headers } = yield* decodeRequest(payload).pipe(Effect.orDie);
      const request = HttpServerRequest.fromWeb(new Request("http://localhost/mcp", { method }));
      const scope = yield* callers.admit(request.modify({ headers: Headers.fromInput(headers) }));
      // ortresd then hands the request itself over, so the refusal is worded in one place.
      if (scope === undefined) return null;
      const { capabilities, thread, client, ...caller } = scope;
      return {
        ...present(caller),
        capabilities: [...capabilities],
        ...(thread === undefined ? {} : { thread: present(thread) }),
        ...(client === undefined
          ? {}
          : {
              client: present({
                ...client,
                linkExpiresAt: client.linkExpiresAt && DateTime.toEpochMillis(client.linkExpiresAt),
              }),
            }),
      };
    }),
  };
});

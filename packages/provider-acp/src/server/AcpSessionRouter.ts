import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import type * as EffectAcpClient from "effect-acp/client";
import * as EffectAcpErrors from "effect-acp/errors";
import type * as EffectAcpProtocol from "effect-acp/protocol";

type AcpClient = EffectAcpClient.AcpClient["Service"];

export type AcpRoutedClientHandlers = Pick<
  AcpClient,
  | "handleRequestPermission"
  | "handleElicitation"
  | "handleMcpConnect"
  | "handleMcpMessage"
  | "handleMcpDisconnect"
  | "handleMcpNotification"
  | "handleReadTextFile"
  | "handleWriteTextFile"
  | "handleCreateTerminal"
  | "handleTerminalOutput"
  | "handleTerminalWaitForExit"
  | "handleTerminalKill"
  | "handleTerminalRelease"
  | "handleSessionUpdate"
  | "handleElicitationComplete"
  | "handleUnknownExtRequest"
  | "handleUnknownExtNotification"
  | "handleExtRequest"
  | "handleExtNotification"
>;

type RequestHandler = (payload: never, context: EffectAcpProtocol.AcpRequestContext) => unknown;
type RequestSlot =
  | "handleRequestPermission"
  | "handleElicitation"
  | "handleMcpConnect"
  | "handleMcpMessage"
  | "handleMcpDisconnect"
  | "handleReadTextFile"
  | "handleWriteTextFile"
  | "handleCreateTerminal"
  | "handleTerminalOutput"
  | "handleTerminalWaitForExit"
  | "handleTerminalKill"
  | "handleTerminalRelease";
const requestSlots: ReadonlyArray<readonly [RequestSlot, string]> = [
  ["handleRequestPermission", "session/request_permission"],
  ["handleElicitation", "session/elicitation"],
  ["handleMcpConnect", "mcp/connect"],
  ["handleMcpMessage", "mcp/message"],
  ["handleMcpDisconnect", "mcp/disconnect"],
  ["handleReadTextFile", "fs/read_text_file"],
  ["handleWriteTextFile", "fs/write_text_file"],
  ["handleCreateTerminal", "terminal/create"],
  ["handleTerminalOutput", "terminal/output"],
  ["handleTerminalWaitForExit", "terminal/wait_for_exit"],
  ["handleTerminalKill", "terminal/kill"],
  ["handleTerminalRelease", "terminal/release"],
];

type Notify = (payload: unknown) => Effect.Effect<void, EffectAcpErrors.AcpError>;
type ExtRequest = (
  payload: unknown,
  context: EffectAcpProtocol.AcpRequestContext,
) => Effect.Effect<unknown, EffectAcpErrors.AcpError>;

/** Per-session callbacks the connection would otherwise call for every request. */
export interface AcpRoutedSessionCallbacks {
  readonly onIncomingRequest?: EffectAcpClient.AcpClientOptions["onIncomingRequest"];
  readonly onOutgoingResponse?: EffectAcpClient.AcpClientOptions["onOutgoingResponse"];
  readonly onOutgoingResponseFailure?: EffectAcpClient.AcpClientOptions["onOutgoingResponseFailure"];
  readonly onTermination: (error: EffectAcpErrors.AcpError) => Effect.Effect<void>;
}

interface RoutedEntry {
  readonly callbacks: AcpRoutedSessionCallbacks;
  readonly requests: Map<RequestSlot, RequestHandler>;
  readonly sessionUpdates: Array<Notify>;
  readonly elicitationCompletions: Array<Notify>;
  mcpNotification?: Notify;
  unknownExtRequest?: Parameters<AcpClient["handleUnknownExtRequest"]>[0];
  unknownExtNotification?: Parameters<AcpClient["handleUnknownExtNotification"]>[0];
  readonly extRequests: Map<string, ExtRequest>;
  readonly extNotifications: Map<string, Notify>;
  readonly sessionIds: Set<string>;
}

export interface AcpRoutedSession {
  readonly handlers: AcpRoutedClientHandlers;
  /** Takes the sessionIds and ACP MCP serverIds a request or response names. */
  readonly claim: (value: unknown) => void;
  readonly release: Effect.Effect<void>;
}

export interface AcpSessionRouter {
  readonly register: (callbacks: AcpRoutedSessionCallbacks) => AcpRoutedSession;
  /** Callbacks for the shared connection; each reaches only the session the request is for. */
  readonly connectionCallbacks: Required<Omit<AcpRoutedSessionCallbacks, "onTermination">>;
  readonly terminate: (error: EffectAcpErrors.AcpError) => Effect.Effect<void>;
  readonly install: (acp: AcpClient) => Effect.Effect<void>;
}

const field = (value: unknown, key: string): string | undefined => {
  if (typeof value !== "object" || value === null) return undefined;
  const found = (value as Record<string, unknown>)[key];
  return typeof found === "string" ? found : undefined;
};

/**
 * Routes one ACP connection's agent-to-client traffic to the session it names, so many
 * `session/new` sessions can share one agent process. Session traffic goes by `sessionId`,
 * `mcp/connect` by `serverId` and later MCP messages by `connectionId`. A message naming an
 * unknown session is logged and dropped (a request is answered with an error).
 */
export function makeAcpSessionRouter(): AcpSessionRouter {
  const entries: Array<RoutedEntry> = [];
  const bySessionId = new Map<string, RoutedEntry>();
  const byServerId = new Map<string, RoutedEntry>();
  const byConnectionId = new Map<string, RoutedEntry>();
  const byRequestId = new Map<string, RoutedEntry>();
  let client: AcpClient | undefined;

  type Resolution =
    | { readonly _tag: "Entry"; readonly entry: RoutedEntry }
    | { readonly _tag: "Unrouted" }
    | { readonly _tag: "Unknown"; readonly key: string };
  const resolve = (payload: unknown): Resolution => {
    for (const [key, index] of [
      ["sessionId", bySessionId],
      ["serverId", byServerId],
      ["connectionId", byConnectionId],
    ] as const) {
      const id = field(payload, key);
      if (id === undefined) continue;
      const entry = index.get(id);
      return entry === undefined
        ? { _tag: "Unknown", key: `${key}=${id}` }
        : { _tag: "Entry", entry };
    }
    return { _tag: "Unrouted" };
  };

  const logDropped = (method: string, key: string) =>
    Effect.logWarning("ACP message for an unknown session was dropped.", { method, key });

  // A request names no session (URL elicitation, some extensions): the oldest session answers.
  const requestEntry = (
    method: string,
    payload: unknown,
  ): Effect.Effect<RoutedEntry, EffectAcpErrors.AcpError> => {
    const resolution = resolve(payload);
    if (resolution._tag === "Entry") return Effect.succeed(resolution.entry);
    const fallback = resolution._tag === "Unrouted" ? entries[0] : undefined;
    if (fallback !== undefined) return Effect.succeed(fallback);
    return logDropped(method, resolution._tag === "Unknown" ? resolution.key : "none").pipe(
      Effect.andThen(
        Effect.fail(
          EffectAcpErrors.AcpRequestError.invalidParams(`No ACP session handles ${method}.`),
        ),
      ),
    );
  };

  // A notification for a session no runtime has claimed yet goes to runtimes still opening
  // theirs: `session/new` metadata arrives before its response names the session.
  const notify = (
    method: string,
    payload: unknown,
    pick: (entry: RoutedEntry) => ReadonlyArray<Notify> | Notify | undefined,
  ) =>
    Effect.suspend(() => {
      const resolution = resolve(payload);
      const targets =
        resolution._tag === "Entry"
          ? [resolution.entry]
          : resolution._tag === "Unrouted"
            ? [...entries]
            : entries.filter((entry) => entry.sessionIds.size === 0);
      if (resolution._tag === "Unknown" && targets.length === 0) {
        return logDropped(method, resolution.key);
      }
      return Effect.forEach(
        targets,
        (entry) => {
          const handlers = pick(entry);
          const list: ReadonlyArray<Notify> =
            handlers === undefined ? [] : typeof handlers === "function" ? [handlers] : handlers;
          return Effect.forEach(list, (handler) => handler(payload), { discard: true });
        },
        { discard: true },
      );
    });

  const dispatchRequest = (slot: RequestSlot, method: string) =>
    ((payload: unknown, context: EffectAcpProtocol.AcpRequestContext) =>
      requestEntry(method, payload).pipe(
        Effect.flatMap((entry) => {
          const handler = entry.requests.get(slot) as
            | ((
                payload: unknown,
                context: EffectAcpProtocol.AcpRequestContext,
              ) => Effect.Effect<unknown, EffectAcpErrors.AcpError>)
            | undefined;
          if (handler === undefined) {
            return Effect.fail(EffectAcpErrors.AcpRequestError.methodNotFound(method));
          }
          return handler(payload, context).pipe(
            Effect.tap((response) =>
              Effect.sync(() => {
                if (slot === "handleMcpConnect") {
                  const connectionId = field(response, "connectionId");
                  if (connectionId !== undefined) byConnectionId.set(connectionId, entry);
                } else if (slot === "handleMcpDisconnect") {
                  const connectionId = field(payload, "connectionId");
                  if (connectionId !== undefined) byConnectionId.delete(connectionId);
                }
              }),
            ),
          );
        }),
      )) as never;

  const registerExtRequest = (method: string) =>
    client?.handleExtRequest(method, Schema.Unknown, (payload, context) =>
      requestEntry(method, payload).pipe(
        Effect.flatMap((entry) => {
          const handler = entry.extRequests.get(method);
          if (handler !== undefined) return handler(payload, context);
          return entry.unknownExtRequest
            ? entry.unknownExtRequest(method, payload, context)
            : Effect.fail(EffectAcpErrors.AcpRequestError.methodNotFound(method));
        }),
      ),
    ) ?? Effect.void;
  const registerExtNotification = (method: string) =>
    client?.handleExtNotification(method, Schema.Unknown, (payload) =>
      notify(method, payload, (entry) => {
        const handler = entry.extNotifications.get(method);
        if (handler !== undefined) return handler;
        const unknown = entry.unknownExtNotification;
        return unknown === undefined ? undefined : (params) => unknown(method, params);
      }),
    ) ?? Effect.void;
  const extRequestMethods = new Set<string>();
  const extNotificationMethods = new Set<string>();

  const sessionHandlers = (entry: RoutedEntry): AcpRoutedClientHandlers => {
    const handlers: Record<string, unknown> = {};
    for (const [slot] of requestSlots) {
      handlers[slot] = (handler: RequestHandler) =>
        Effect.sync(() => {
          entry.requests.set(slot, handler);
        });
    }
    return {
      ...(handlers as Pick<AcpRoutedClientHandlers, RequestSlot>),
      handleMcpNotification: (handler) =>
        Effect.sync(() => {
          entry.mcpNotification = handler as Notify;
        }),
      handleSessionUpdate: (handler) =>
        Effect.sync(() => {
          entry.sessionUpdates.push(handler as Notify);
        }),
      handleElicitationComplete: (handler) =>
        Effect.sync(() => {
          entry.elicitationCompletions.push(handler as Notify);
        }),
      handleUnknownExtRequest: (handler) =>
        Effect.sync(() => {
          entry.unknownExtRequest = handler;
        }),
      handleUnknownExtNotification: (handler) =>
        Effect.sync(() => {
          entry.unknownExtNotification = handler;
        }),
      handleExtRequest: (method, payload, handler) => {
        const decode = Schema.decodeUnknownEffect(payload);
        entry.extRequests.set(method, (params, context) =>
          decode(params).pipe(
            Effect.mapError((error) =>
              EffectAcpErrors.AcpRequestError.invalidExtensionPayload(method, error),
            ),
            Effect.flatMap((decoded) => handler(decoded, context)),
          ),
        );
        if (extRequestMethods.has(method)) return Effect.void;
        extRequestMethods.add(method);
        return registerExtRequest(method);
      },
      handleExtNotification: (method, payload, handler) => {
        const decode = Schema.decodeUnknownEffect(payload);
        entry.extNotifications.set(method, (params) =>
          decode(params).pipe(
            Effect.mapError((error) =>
              EffectAcpErrors.AcpRequestError.invalidExtensionPayload(method, error),
            ),
            Effect.flatMap(handler),
          ),
        );
        if (extNotificationMethods.has(method)) return Effect.void;
        extNotificationMethods.add(method);
        return registerExtNotification(method);
      },
    };
  };

  const removeFrom = (index: Map<string, RoutedEntry>, entry: RoutedEntry) => {
    for (const [key, value] of index) if (value === entry) index.delete(key);
  };

  const requestCallbackEntry = (requestId: string, remove: boolean) => {
    const entry = byRequestId.get(requestId);
    if (remove) byRequestId.delete(requestId);
    return entry;
  };

  return {
    register: (callbacks) => {
      const entry: RoutedEntry = {
        callbacks,
        requests: new Map(),
        sessionUpdates: [],
        elicitationCompletions: [],
        extRequests: new Map(),
        extNotifications: new Map(),
        sessionIds: new Set(),
      };
      entries.push(entry);
      return {
        handlers: sessionHandlers(entry),
        claim: (value) => {
          const sessionId = field(value, "sessionId");
          if (sessionId !== undefined) {
            entry.sessionIds.add(sessionId);
            bySessionId.set(sessionId, entry);
          }
          const servers =
            typeof value === "object" && value !== null
              ? (value as { readonly mcpServers?: unknown }).mcpServers
              : undefined;
          if (Array.isArray(servers)) {
            for (const server of servers) {
              const serverId = field(server, "serverId");
              if (serverId !== undefined) byServerId.set(serverId, entry);
            }
          }
        },
        release: Effect.sync(() => {
          const index = entries.indexOf(entry);
          if (index >= 0) entries.splice(index, 1);
          for (const map of [bySessionId, byServerId, byConnectionId, byRequestId]) {
            removeFrom(map, entry);
          }
        }),
      };
    },
    connectionCallbacks: {
      onIncomingRequest: (requestId, method, payload) => {
        const resolution = resolve(payload);
        const entry =
          resolution._tag === "Entry"
            ? resolution.entry
            : resolution._tag === "Unrouted"
              ? entries[0]
              : undefined;
        if (entry === undefined) return Effect.void;
        byRequestId.set(requestId, entry);
        return entry.callbacks.onIncomingRequest?.(requestId, method, payload) ?? Effect.void;
      },
      onOutgoingResponse: (requestId) =>
        requestCallbackEntry(requestId, true)?.callbacks.onOutgoingResponse?.(requestId) ??
        Effect.void,
      onOutgoingResponseFailure: (requestId, error) =>
        requestCallbackEntry(requestId, true)?.callbacks.onOutgoingResponseFailure?.(
          requestId,
          error,
        ) ?? Effect.void,
    },
    terminate: (error) =>
      Effect.forEach([...entries], (entry) => entry.callbacks.onTermination(error), {
        discard: true,
      }),
    install: Effect.fnUntraced(function* (acp: AcpClient) {
      client = acp;
      for (const [slot, method] of requestSlots) {
        yield* (acp[slot] as (handler: never) => Effect.Effect<void>)(
          dispatchRequest(slot, method),
        );
      }
      yield* acp.handleMcpNotification((payload) =>
        notify("mcp/message", payload, (entry) => entry.mcpNotification),
      );
      yield* acp.handleSessionUpdate((payload) =>
        notify("session/update", payload, (entry) => entry.sessionUpdates),
      );
      yield* acp.handleElicitationComplete((payload) =>
        notify("session/elicitation/complete", payload, (entry) => entry.elicitationCompletions),
      );
      yield* acp.handleUnknownExtRequest((method, payload, context) =>
        requestEntry(method, payload).pipe(
          Effect.flatMap((entry) =>
            entry.unknownExtRequest
              ? entry.unknownExtRequest(method, payload, context)
              : Effect.fail(EffectAcpErrors.AcpRequestError.methodNotFound(method)),
          ),
        ),
      );
      yield* acp.handleUnknownExtNotification((method, payload) =>
        notify(method, payload, (entry) => {
          const unknown = entry.unknownExtNotification;
          return unknown === undefined ? undefined : (params) => unknown(method, params);
        }),
      );
    }),
  };
}

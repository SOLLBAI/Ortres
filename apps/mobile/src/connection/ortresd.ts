import {
  APPROVAL_PENDING_FAST_RETRIES,
  APPROVAL_PENDING_RETRY_DELAY_MS,
  BACKOFF_RESET_AFTER_MS,
  SESSION_LOSS_RETRY_DELAY_MS,
  ConnectionTransientError,
  retryDelayMs,
  type ConnectionAttemptError,
  type PreparedHttpAuthorization,
} from "@ortres/client-runtime/connection";
import {
  resolveRemoteDpopWebSocketConnectionUrl,
  resolveRemoteWebSocketConnectionUrl,
} from "@ortres/client-runtime/authorization";
import { recordServerClock, observeServerTime, toServerClock } from "@ortres/client-runtime/clock";
import type { EnvironmentId } from "@ortres/contracts";
import { SOCKET_E2EE_QUERY_PARAM } from "@ortres/shared/socketE2ee";
import { SOCKET_FRAME_PARTS_QUERY_PARAM } from "@ortres/shared/socketFrameParts";
import * as Effect from "effect/Effect";

export const ORTRESD_WEBSOCKET_TICKET_PATH = "/api/auth/websocket-ticket";

export type OrtresdTicketUse = "rpc";

/** The ticket path for an audience, or the bare path older servers answer. */
export function ortresdTicketPath(use?: OrtresdTicketUse): string {
  return use === undefined
    ? ORTRESD_WEBSOCKET_TICKET_PATH
    : `${ORTRESD_WEBSOCKET_TICKET_PATH}/${use}`;
}

export function ortresdTicketUrl(httpBaseUrl: string, use?: OrtresdTicketUse): string {
  return `${httpBaseUrl.replace(/\/+$/, "")}${ortresdTicketPath(use)}`;
}

function normalizeRpcSocketUrl(wsBaseUrl: string): URL {
  const url = new URL(wsBaseUrl);
  if (url.pathname === "" || url.pathname === "/") url.pathname = "/ws";
  return url;
}

export interface OrtresdSocketAuthParams {
  readonly wsBaseUrl: string;
  readonly ticket: string;
  readonly dpopProof?: string;
  readonly frameParts?: boolean;
  readonly e2ee?: boolean;
}

/** Builds the authenticated RPC socket URL the native client upgrades. */
export function buildOrtresdSocketUrl(input: OrtresdSocketAuthParams): string {
  const url = normalizeRpcSocketUrl(input.wsBaseUrl);
  url.searchParams.set("wsTicket", input.ticket);
  if (input.dpopProof !== undefined) url.searchParams.set("dpop", input.dpopProof);
  applyOrtresdSocketParams(url, input);
  return url.toString();
}

function applyOrtresdSocketParams(
  url: URL,
  options: { readonly frameParts?: boolean; readonly e2ee?: boolean },
): void {
  if (options.frameParts !== false) {
    url.searchParams.set(SOCKET_FRAME_PARTS_QUERY_PARAM, "1");
  }
  if (options.e2ee === true) {
    url.searchParams.set(SOCKET_E2EE_QUERY_PARAM, "1");
  }
}

/** Adds the socket options every Ortresd RPC session asks for to an already authorized URL. */
export function withOrtresdSocketParams(
  socketUrl: string,
  options: { readonly frameParts?: boolean; readonly e2ee?: boolean } = {},
): string {
  const url = new URL(socketUrl);
  applyOrtresdSocketParams(url, options);
  return url.toString();
}

export interface OrtresdDpopProofInput {
  readonly method: "GET" | "POST";
  readonly url: string;
  readonly accessToken: string;
}

export interface OrtresdAuthHandshakeInput<E = never> {
  readonly httpBaseUrl: string;
  readonly wsBaseUrl: string;
  readonly authorization: PreparedHttpAuthorization & {
    readonly createProof?: (input: OrtresdDpopProofInput) => Effect.Effect<string, E>;
  };
  readonly e2eeServerIdentityKey?: string;
  readonly timeoutMs?: number;
}

export interface OrtresdAuthHandshake {
  readonly socketUrl: string;
  readonly ticketUrl: string;
  readonly legacyTicketUrl: string;
}

/**
 * Mints an RPC WebSocket ticket with the environment's HTTP authorization and
 * returns the upgrade URL. Bearer and DPoP tickets use the same routes as the
 * existing Node path, so ortresd answers them through the same server.
 */
export const ortresdAuthHandshake = Effect.fn("mobile.connection.ortresd.authHandshake")(function* <
  E,
>(input: OrtresdAuthHandshakeInput<E>) {
  const common = {
    httpBaseUrl: input.httpBaseUrl,
    wsBaseUrl: input.wsBaseUrl,
    ...(input.timeoutMs === undefined ? {} : { timeoutMs: input.timeoutMs }),
  };
  const authorization = input.authorization;
  let socketUrl: string;
  if (authorization._tag === "Bearer") {
    socketUrl = yield* resolveRemoteWebSocketConnectionUrl({
      ...common,
      bearerToken: authorization.token,
    });
  } else {
    const createProof = authorization.createProof;
    if (createProof === undefined) {
      return yield* Effect.die(
        new Error("DPoP WebSocket handshake requires a proof signer for the client key."),
      );
    }
    socketUrl = yield* resolveRemoteDpopWebSocketConnectionUrl({
      ...common,
      accessToken: authorization.accessToken,
      createProof: ({ method, url, accessToken }) => createProof({ method, url, accessToken }),
    });
  }
  return {
    socketUrl: withOrtresdSocketParams(socketUrl, {
      e2ee: input.e2eeServerIdentityKey !== undefined,
    }),
    ticketUrl: ortresdTicketUrl(input.httpBaseUrl, "rpc"),
    legacyTicketUrl: ortresdTicketUrl(input.httpBaseUrl),
  } satisfies OrtresdAuthHandshake;
});

export type OrtresdHandshakeFailureKind =
  | "authentication"
  | "permission"
  | "approval-pending"
  | "clock-skew"
  | "configuration"
  | "transient";

export interface OrtresdHandshakeFailure {
  readonly kind: OrtresdHandshakeFailureKind;
  readonly retryable: boolean;
  readonly legacyFallback: boolean;
  readonly reason: string | null;
  readonly dpopFailureReason: string | null;
  readonly traceId: string | null;
}

function stringField(body: unknown, key: string): string | null {
  if (typeof body !== "object" || body === null || !(key in body)) return null;
  const value = (body as Record<string, unknown>)[key];
  return typeof value === "string" ? value : null;
}

/** Reads the environment's auth response shape (`code`, `reason`, `dpopFailureReason`). */
export function classifyOrtresdHandshakeFailure(input: {
  readonly status: number;
  readonly body?: unknown;
}): OrtresdHandshakeFailure {
  const code = stringField(input.body, "code");
  const reason = stringField(input.body, "reason");
  const dpopFailureReason = stringField(input.body, "dpopFailureReason");
  const traceId = stringField(input.body, "traceId");
  const base = {
    legacyFallback: input.status === 404,
    reason,
    dpopFailureReason,
    traceId,
  } as const;
  if (code === "auth_invalid") {
    if (dpopFailureReason === "time_window") {
      return { ...base, kind: "clock-skew", retryable: false };
    }
    return { ...base, kind: "authentication", retryable: false };
  }
  if (code === "insufficient_scope" || code === "operation_forbidden") {
    return { ...base, kind: "permission", retryable: false };
  }
  if (code === "connect_approval_pending") {
    return { ...base, kind: "approval-pending", retryable: true };
  }
  if (input.status === 401) return { ...base, kind: "authentication", retryable: false };
  if (input.status === 403) return { ...base, kind: "permission", retryable: false };
  if (input.status === 408 || input.status === 429 || input.status >= 500) {
    return { ...base, kind: "transient", retryable: true };
  }
  return { ...base, kind: "configuration", retryable: false };
}

export type NativeNetworkStatus = "unknown" | "offline" | "online";
export type NativeConnectionPhase = "idle" | "connecting" | "connected" | "waiting" | "blocked";
export type NativeBlockedReason = Extract<
  ConnectionAttemptError,
  { readonly _tag: "ConnectionBlockedError" }
>["reason"];
export type NativeWakeup = "application-active" | "network-changed" | "credentials-changed";

export interface NativeReconnectState {
  readonly phase: NativeConnectionPhase;
  readonly network: NativeNetworkStatus;
  readonly failures: number;
  readonly backoffFailures: number;
  readonly approvalWaits: number;
  readonly retryAtMs: number | null;
  readonly connectedAtMs: number | null;
  readonly lastFailure: ConnectionAttemptError | null;
  readonly blockedReason: NativeBlockedReason | null;
}

export function initialNativeReconnectState(
  network: NativeNetworkStatus = "unknown",
): NativeReconnectState {
  return {
    phase: "idle",
    network,
    failures: 0,
    backoffFailures: 0,
    approvalWaits: 0,
    retryAtMs: null,
    connectedAtMs: null,
    lastFailure: null,
    blockedReason: null,
  };
}

function resetLadder(state: NativeReconnectState): NativeReconnectState {
  return {
    ...state,
    failures: 0,
    backoffFailures: 0,
    approvalWaits: 0,
    retryAtMs: null,
    connectedAtMs: null,
    lastFailure: null,
    blockedReason: null,
  };
}

export function beginNativeConnect(state: NativeReconnectState): NativeReconnectState {
  if (state.network === "offline") {
    return { ...state, phase: "waiting", retryAtMs: null };
  }
  return { ...state, phase: "connecting", retryAtMs: null, lastFailure: null };
}

export function nativeConnectionEstablished(
  state: NativeReconnectState,
  nowMs: number,
): NativeReconnectState {
  return {
    ...resetLadder(state),
    phase: "connected",
    connectedAtMs: nowMs,
  };
}

export function nativeConnectionLost(
  state: NativeReconnectState,
  input: { readonly nowMs: number; readonly random: number; readonly wasClean: boolean },
): NativeReconnectState {
  const stable =
    state.connectedAtMs !== null && input.nowMs - state.connectedAtMs >= BACKOFF_RESET_AFTER_MS;
  const base = stable ? resetLadder(state) : { ...state, retryAtMs: null, connectedAtMs: null };
  if (!input.wasClean) {
    return attemptFailedWith(base, {
      nowMs: input.nowMs,
      random: Math.min(1, Math.max(0, input.random)),
      error: state.lastFailure ?? transportFailure(),
    });
  }
  const delayMs = Math.round(
    SESSION_LOSS_RETRY_DELAY_MS * (0.5 + Math.min(1, Math.max(0, input.random)) / 2),
  );
  return {
    ...base,
    phase: "waiting",
    failures: state.failures + 1,
    retryAtMs: input.nowMs + delayMs,
    connectedAtMs: null,
  };
}

function transportFailure(): ConnectionAttemptError {
  return new ConnectionTransientError({
    reason: "transport",
    detail: "The native connection dropped.",
  });
}

export function nativeAttemptFailed(
  state: NativeReconnectState,
  input: {
    readonly nowMs: number;
    readonly error: ConnectionAttemptError;
    readonly random: number;
  },
): NativeReconnectState {
  return attemptFailedWith(state, input);
}

function attemptFailedWith(
  state: NativeReconnectState,
  input: {
    readonly nowMs: number;
    readonly error: ConnectionAttemptError;
    readonly random: number;
  },
): NativeReconnectState {
  const { error, nowMs } = input;
  const random = Math.min(1, Math.max(0, input.random));
  if (error._tag === "ConnectionBlockedError") {
    return {
      ...state,
      phase: "blocked",
      failures: state.failures + 1,
      retryAtMs: null,
      connectedAtMs: null,
      lastFailure: error,
      blockedReason: error.reason,
    };
  }
  if (error.reason === "approval-pending" && state.approvalWaits < APPROVAL_PENDING_FAST_RETRIES) {
    return {
      ...state,
      phase: "waiting",
      failures: state.failures + 1,
      approvalWaits: state.approvalWaits + 1,
      retryAtMs: nowMs + APPROVAL_PENDING_RETRY_DELAY_MS,
      connectedAtMs: null,
      lastFailure: error,
      blockedReason: null,
    };
  }
  if (state.network === "offline" || error.reason === "network") {
    return {
      ...state,
      phase: "waiting",
      failures: state.failures + 1,
      retryAtMs: null,
      connectedAtMs: null,
      lastFailure: error,
      blockedReason: null,
    };
  }
  const backoffFailures = state.backoffFailures + 1;
  return {
    ...state,
    phase: "waiting",
    failures: state.failures + 1,
    backoffFailures,
    retryAtMs: nowMs + retryDelayMs(backoffFailures - 1, random),
    connectedAtMs: null,
    lastFailure: error,
    blockedReason: null,
  };
}

export function nativeWakeup(
  state: NativeReconnectState,
  input: { readonly wakeup: NativeWakeup },
): NativeReconnectState {
  if (input.wakeup === "credentials-changed") {
    if (state.blockedReason === null) return state;
    return { ...resetLadder(state), phase: "connecting", connectedAtMs: null };
  }
  if (state.network === "offline") {
    return { ...state, phase: "waiting", retryAtMs: null };
  }
  if (state.phase === "connected" || state.phase === "connecting") return state;
  return {
    ...resetLadder(state),
    phase: "connecting",
    connectedAtMs: null,
  };
}

export function nativeNetworkChanged(
  state: NativeReconnectState,
  input: { readonly network: NativeNetworkStatus },
): NativeReconnectState {
  if (input.network === state.network) return state;
  if (input.network === "offline") {
    return {
      ...state,
      network: input.network,
      phase: state.phase === "connected" ? "connected" : "waiting",
      retryAtMs: state.phase === "connected" ? state.retryAtMs : null,
    };
  }
  if (state.phase === "waiting" || state.phase === "connecting") {
    return {
      ...resetLadder(state),
      network: input.network,
      phase: "connecting",
      connectedAtMs: null,
    };
  }
  return { ...state, network: input.network };
}

export function nativeRetryDueInMs(state: NativeReconnectState, nowMs: number): number | null {
  if (state.retryAtMs === null) return null;
  return Math.max(0, state.retryAtMs - nowMs);
}

function parseServerTimeMs(serverTime: string | undefined): number | undefined {
  if (serverTime === undefined) return undefined;
  const parsed = Date.parse(serverTime);
  return Number.isFinite(parsed) ? parsed : undefined;
}

/**
 * Per-environment server clock offsets for the native client. Reuses the shared
 * clock store so timers, deadlines and reconnect probes observe one offset.
 */
export class NativeServerClock {
  recordConfigSnapshot(
    environmentId: EnvironmentId,
    input: {
      readonly serverTime: string | undefined;
      readonly requestedAtMs: number;
      readonly receivedAtMs: number;
    },
  ): void {
    recordServerClock(environmentId, {
      serverTimeMs: parseServerTimeMs(input.serverTime),
      requestedAtMs: input.requestedAtMs,
      receivedAtMs: input.receivedAtMs,
    });
  }

  recordProbe(
    environmentId: EnvironmentId,
    input: {
      readonly serverTime: string | undefined;
      readonly requestedAtMs: number;
      readonly receivedAtMs: number;
    },
  ): void {
    const serverTimeMs = parseServerTimeMs(input.serverTime);
    if (serverTimeMs === undefined) return;
    recordServerClock(environmentId, {
      serverTimeMs,
      requestedAtMs: input.requestedAtMs,
      receivedAtMs: input.receivedAtMs,
    });
  }

  observe(
    environmentId: EnvironmentId,
    input: { readonly serverTimeMs: number; readonly receivedAtMs: number },
  ): void {
    observeServerTime(environmentId, input.serverTimeMs, input.receivedAtMs);
  }

  toServerClock(environmentId: EnvironmentId, clientMs: number): number {
    return toServerClock(environmentId, clientMs);
  }

  offsetMs(environmentId: EnvironmentId): number {
    return toServerClock(environmentId, 0);
  }

  serverDeadline(environmentId: EnvironmentId, clientNowMs: number, delayMs: number): number {
    return toServerClock(environmentId, clientNowMs) + delayMs;
  }

  isDeadlinePassed(
    environmentId: EnvironmentId,
    deadlineServerMs: number,
    clientNowMs: number,
  ): boolean {
    return toServerClock(environmentId, clientNowMs) >= deadlineServerMs;
  }
}

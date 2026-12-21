import {
  BACKOFF_RESET_AFTER_MS,
  ConnectionBlockedError,
  ConnectionTransientError,
  SESSION_LOSS_RETRY_DELAY_MS,
  retryDelayMs,
} from "@ortres/client-runtime/connection";
import { EnvironmentId } from "@ortres/contracts";
import { describe, expect, it } from "@effect/vitest";

import {
  NativeServerClock,
  beginNativeConnect,
  buildOrtresdSocketUrl,
  classifyOrtresdHandshakeFailure,
  initialNativeReconnectState,
  nativeAttemptFailed,
  nativeConnectionEstablished,
  nativeConnectionLost,
  nativeNetworkChanged,
  nativeRetryDueInMs,
  nativeWakeup,
  ortresdTicketPath,
  ortresdTicketUrl,
  withOrtresdSocketParams,
} from "./ortresd";

const transport = () =>
  new ConnectionTransientError({
    reason: "transport",
    detail: "The native connection dropped.",
  });

describe("ortresd auth handshake", () => {
  it("builds the audience ticket path with a bare legacy fallback", () => {
    expect(ortresdTicketPath("rpc")).toBe("/api/auth/websocket-ticket/rpc");
    expect(ortresdTicketPath()).toBe("/api/auth/websocket-ticket");
    expect(ortresdTicketUrl("https://host.example/", "rpc")).toBe(
      "https://host.example/api/auth/websocket-ticket/rpc",
    );
    expect(ortresdTicketUrl("http://127.0.0.1:3773", undefined)).toBe(
      "http://127.0.0.1:3773/api/auth/websocket-ticket",
    );
  });

  it("builds the upgrade URL with ticket, DPoP proof and frame parts", () => {
    const url = new URL(
      buildOrtresdSocketUrl({
        wsBaseUrl: "wss://host.example/",
        ticket: "ticket-1",
        dpopProof: "proof-1",
      }),
    );
    expect(url.pathname).toBe("/ws");
    expect(url.searchParams.get("wsTicket")).toBe("ticket-1");
    expect(url.searchParams.get("dpop")).toBe("proof-1");
    expect(url.searchParams.get("frameParts")).toBe("1");
    expect(url.searchParams.get("e2ee")).toBeNull();
  });

  it("keeps the socket path and conditionally asks for E2EE", () => {
    const url = new URL(
      buildOrtresdSocketUrl({
        wsBaseUrl: "wss://host.example/custom/socket",
        ticket: "ticket-2",
        e2ee: true,
      }),
    );
    expect(url.pathname).toBe("/custom/socket");
    expect(url.searchParams.get("wsTicket")).toBe("ticket-2");
    expect(url.searchParams.get("e2ee")).toBe("1");
  });

  it("adds socket params to a URL the authorization service already minted", () => {
    const prepared = "wss://host.example/ws?wsTicket=already-there";
    const withE2ee = new URL(withOrtresdSocketParams(prepared, { e2ee: true }));
    expect(withE2ee.searchParams.get("wsTicket")).toBe("already-there");
    expect(withE2ee.searchParams.get("frameParts")).toBe("1");
    expect(withE2ee.searchParams.get("e2ee")).toBe("1");

    const noFrameParts = new URL(withOrtresdSocketParams(prepared, { frameParts: false }));
    expect(noFrameParts.searchParams.get("frameParts")).toBeNull();
  });

  it("classifies DPoP clock skew, approval waits and blocked auth attempts", () => {
    expect(
      classifyOrtresdHandshakeFailure({
        status: 401,
        body: {
          code: "auth_invalid",
          reason: "invalid_credential",
          dpopFailureReason: "time_window",
          traceId: "trace-1",
        },
      }),
    ).toEqual({
      kind: "clock-skew",
      retryable: false,
      legacyFallback: false,
      reason: "invalid_credential",
      dpopFailureReason: "time_window",
      traceId: "trace-1",
    });
    expect(
      classifyOrtresdHandshakeFailure({
        status: 401,
        body: { code: "auth_invalid", reason: "invalid_credential" },
      }).kind,
    ).toBe("authentication");
    expect(
      classifyOrtresdHandshakeFailure({
        status: 403,
        body: { code: "connect_approval_pending", traceId: "trace-2" },
      }),
    ).toMatchObject({ kind: "approval-pending", retryable: true });
    expect(
      classifyOrtresdHandshakeFailure({
        status: 403,
        body: { code: "insufficient_scope", requiredScope: "access:write" },
      }).kind,
    ).toBe("permission");
    expect(classifyOrtresdHandshakeFailure({ status: 404 })).toMatchObject({
      kind: "configuration",
      legacyFallback: true,
    });
    expect(classifyOrtresdHandshakeFailure({ status: 503 })).toMatchObject({
      kind: "transient",
      retryable: true,
    });
  });
});

describe("native reconnect backoff", () => {
  it("uses the shared jittered exponential ladder capped at five minutes", () => {
    expect(retryDelayMs(0, 0)).toBe(1_000);
    expect(retryDelayMs(0, 1)).toBe(2_000);
    expect(retryDelayMs(1, 0)).toBe(2_000);
    expect(retryDelayMs(1, 1)).toBe(4_000);
    expect(retryDelayMs(2, 0.5)).toBe(6_000);
    expect(retryDelayMs(20, 1)).toBe(300_000);
  });

  it("climbs the ladder on transient failures and schedules the retry time", () => {
    const first = nativeAttemptFailed(initialNativeReconnectState("online"), {
      nowMs: 1_000,
      random: 0,
      error: transport(),
    });
    expect(first.phase).toBe("waiting");
    expect(first.backoffFailures).toBe(1);
    expect(first.retryAtMs).toBe(2_000);
    expect(nativeRetryDueInMs(first, 1_500)).toBe(500);

    const second = nativeAttemptFailed(first, {
      nowMs: 2_000,
      random: 1,
      error: transport(),
    });
    expect(second.backoffFailures).toBe(2);
    expect(second.retryAtMs).toBe(6_000);
  });

  it("keeps approval waits at four seconds until the fast retry budget ends", () => {
    const approval = new ConnectionTransientError({
      reason: "approval-pending",
      detail: "This device is waiting for approval on the host.",
    });
    let state = initialNativeReconnectState("online");
    for (let index = 0; index < 150; index += 1) {
      state = nativeAttemptFailed(state, {
        nowMs: index * 4_000,
        random: 0,
        error: approval,
      });
      expect(state.retryAtMs).toBe(index * 4_000 + 4_000);
      expect(state.backoffFailures).toBe(0);
    }
    expect(state.approvalWaits).toBe(150);
    const afterBudget = nativeAttemptFailed(state, {
      nowMs: 1_000_000,
      random: 0,
      error: approval,
    });
    expect(afterBudget.backoffFailures).toBe(1);
    expect(afterBudget.retryAtMs).toBe(1_001_000);
  });

  it("blocks on auth failures until credentials change", () => {
    const blocked = nativeAttemptFailed(initialNativeReconnectState("online"), {
      nowMs: 500,
      random: 0,
      error: new ConnectionBlockedError({ reason: "authentication", detail: "refused" }),
    });
    expect(blocked.phase).toBe("blocked");
    expect(blocked.blockedReason).toBe("authentication");
    expect(blocked.retryAtMs).toBeNull();

    const retried = nativeWakeup(blocked, { wakeup: "credentials-changed" });
    expect(retried.phase).toBe("connecting");
    expect(retried.blockedReason).toBeNull();
    expect(retried.backoffFailures).toBe(0);
  });

  it("waits offline without a timer and reconnects when the network returns", () => {
    const offline = nativeNetworkChanged(initialNativeReconnectState("online"), {
      network: "offline",
    });
    expect(offline.phase).toBe("waiting");
    const failed = nativeAttemptFailed(offline, {
      nowMs: 100,
      random: 0,
      error: new ConnectionTransientError({ reason: "network", detail: "offline" }),
    });
    expect(failed.retryAtMs).toBeNull();

    const online = nativeNetworkChanged(failed, { network: "online" });
    expect(online.phase).toBe("connecting");
    expect(online.backoffFailures).toBe(0);
  });

  it("resets the ladder after a connection stays up for thirty seconds", () => {
    let state = initialNativeReconnectState("online");
    state = nativeAttemptFailed(state, { nowMs: 0, random: 1, error: transport() });
    state = nativeAttemptFailed(state, { nowMs: 1, random: 1, error: transport() });
    expect(state.backoffFailures).toBe(2);

    const established = nativeConnectionEstablished(state, 10_000);
    expect(established.phase).toBe("connected");
    expect(established.backoffFailures).toBe(0);
    expect(established.connectedAtMs).toBe(10_000);

    const cleanDrop = nativeConnectionLost(established, {
      nowMs: 10_000 + BACKOFF_RESET_AFTER_MS,
      random: 0,
      wasClean: true,
    });
    expect(cleanDrop.phase).toBe("waiting");
    expect(cleanDrop.retryAtMs).toBe(
      10_000 + BACKOFF_RESET_AFTER_MS + Math.round(SESSION_LOSS_RETRY_DELAY_MS * 0.5),
    );
    expect(cleanDrop.backoffFailures).toBe(0);

    const unclean = nativeConnectionLost(established, {
      nowMs: 10_000 + 5_000,
      random: 0.5,
      wasClean: false,
    });
    expect(unclean.backoffFailures).toBe(1);
    expect(unclean.retryAtMs).toBe(15_000 + 1_500);
  });

  it("does not reconnect from idle until asked or woken", () => {
    const idle = initialNativeReconnectState("online");
    expect(beginNativeConnect(idle).phase).toBe("connecting");
    expect(nativeWakeup(idle, { wakeup: "application-active" }).phase).toBe("connecting");
    expect(
      nativeWakeup(initialNativeReconnectState("offline"), { wakeup: "network-changed" }).phase,
    ).toBe("waiting");
  });
});

describe("native server clock", () => {
  it("records config snapshots, probe answers and observed host timestamps", () => {
    const clock = new NativeServerClock();
    const ahead = EnvironmentId.make("native-clock-ahead");
    const hour = 3_600_000;

    clock.recordConfigSnapshot(ahead, {
      serverTime: new Date(hour + 1_000).toISOString(),
      requestedAtMs: 900,
      receivedAtMs: 1_050,
    });
    expect(clock.offsetMs(ahead)).toBe(hour - 50);
    expect(clock.toServerClock(ahead, 2_050)).toBe(hour + 2_000);

    clock.recordProbe(ahead, {
      serverTime: "not-a-date",
      requestedAtMs: 0,
      receivedAtMs: 1,
    });
    expect(clock.offsetMs(ahead)).toBe(hour - 50);

    clock.recordConfigSnapshot(ahead, {
      serverTime: new Date(1_000).toISOString(),
      requestedAtMs: 0,
      receivedAtMs: 1,
    });
    expect(clock.offsetMs(ahead)).toBe(999);
    clock.recordConfigSnapshot(ahead, {
      serverTime: new Date(2_000).toISOString(),
      requestedAtMs: 1_000,
      receivedAtMs: 2_000,
    });
    expect(clock.offsetMs(ahead)).toBe(0);

    const behind = EnvironmentId.make("native-clock-behind");
    clock.recordConfigSnapshot(behind, {
      serverTime: new Date(1_000).toISOString(),
      requestedAtMs: hour + 900,
      receivedAtMs: hour + 1_050,
    });
    expect(clock.toServerClock(behind, hour + 1_900)).toBe(2_000);

    clock.observe(behind, { serverTimeMs: hour + 10_000, receivedAtMs: hour + 10_050 });
    expect(clock.offsetMs(behind)).toBe(-50);
  });

  it("clears the offset for a missing config snapshot and applies deadlines on server time", () => {
    const clock = new NativeServerClock();
    const env = EnvironmentId.make("native-clock-deadline");
    clock.recordConfigSnapshot(env, {
      serverTime: new Date(3_600_000).toISOString(),
      requestedAtMs: 0,
      receivedAtMs: 0,
    });
    expect(clock.offsetMs(env)).toBe(3_600_000);
    const deadline = clock.serverDeadline(env, 1_000, 500);
    expect(deadline).toBe(3_601_500);
    expect(clock.isDeadlinePassed(env, deadline, 1_499)).toBe(false);
    expect(clock.isDeadlinePassed(env, deadline, 1_500)).toBe(true);

    clock.recordConfigSnapshot(env, {
      serverTime: undefined,
      requestedAtMs: 0,
      receivedAtMs: 0,
    });
    expect(clock.offsetMs(env)).toBe(0);
  });
});

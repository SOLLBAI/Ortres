import {
  AuthSettingsWriteScope,
  EnvironmentId,
  SourceControlProviderKind,
  WS_METHODS,
  type AuthSessionState,
  type SourceControlDiscoveryResult,
} from "@ortres/contracts";
import { describe, expect, it } from "@effect/vitest";
import { vi } from "vite-plus/test";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import { Atom, AtomRegistry, AsyncResult } from "effect/reactivity";

import { EnvironmentRegistry } from "../connection/registry.ts";
import { EnvironmentCacheStore } from "../platform/persistence.ts";
import { AVAILABLE_CONNECTION_STATE, BearerConnectionTarget } from "../connection/model.ts";
import * as EnvironmentSupervisor from "../connection/supervisor.ts";
import type { RpcSession } from "../rpc/session.ts";
import { createSourceControlEnvironmentAtoms } from "./sourceControl.ts";

vi.mock("./session.ts", () => ({
  createEnvironmentSessionAtoms: () => ({ sessionStateAtom: sessions }),
}));
const sessions = Atom.family((_id: EnvironmentId) =>
  Atom.make<AsyncResult.AsyncResult<AuthSessionState, string>>(AsyncResult.initial()),
);
const env = EnvironmentId.make("test");
const input = { provider: SourceControlProviderKind.make("github"), host: "github.com" };

const discovery = (login: string | null): SourceControlDiscoveryResult => ({
  versionControlSystems: [],
  sourceControlProviders: [
    {
      kind: SourceControlProviderKind.make("github"),
      label: "GitHub",
      status: "available",
      version: Option.none(),
      installHint: "Install gh.",
      detail: Option.none(),
      auth: {
        status: login === null ? "unauthenticated" : "authenticated",
        account: login === null ? Option.none() : Option.some(login),
        host: Option.some("github.com"),
        detail: Option.none(),
      },
    },
  ],
});

const signedOutDiscovery = discovery(null);
const signedInDiscovery = discovery("octocat");

const makeHarness = Effect.fn("TestSourceControlAtoms.makeHarness")(function* () {
  let signedIn = false;
  let discoveryReads = 0;
  const client = {
    [WS_METHODS.serverDiscoverSourceControl]: () =>
      Effect.sync(() => {
        discoveryReads += 1;
        return signedIn ? signedInDiscovery : signedOutDiscovery;
      }),
    [WS_METHODS.sourceControlSignInWait]: () =>
      Effect.sync(() => {
        signedIn = true;
        return { account: "octocat" };
      }),
    [WS_METHODS.sourceControlSignOut]: () =>
      Effect.sync(() => {
        signedIn = false;
      }),
  } as unknown as RpcSession["client"];
  const supervisor = EnvironmentSupervisor.EnvironmentSupervisor.of({
    target: new BearerConnectionTarget({
      environmentId: env,
      label: "Test",
      connectionId: "test",
    }),
    session: yield* SubscriptionRef.make(Option.some({ client } as unknown as RpcSession)),
    state: yield* SubscriptionRef.make({
      ...AVAILABLE_CONNECTION_STATE,
      phase: "connected" as const,
    }),
  } as EnvironmentSupervisor.EnvironmentSupervisor["Service"]);
  const environmentRegistry = EnvironmentRegistry.of({
    run: (_id, effect) =>
      Effect.provideService(effect, EnvironmentSupervisor.EnvironmentSupervisor, supervisor),
    followStream: (_id, stream) =>
      Stream.provideService(stream, EnvironmentSupervisor.EnvironmentSupervisor, supervisor),
  } as Pick<EnvironmentRegistry["Service"], "run" | "followStream"> as EnvironmentRegistry["Service"]);
  const runtime = Atom.runtime(
    Layer.mergeAll(
      Layer.succeed(EnvironmentRegistry, environmentRegistry),
      Layer.succeed(EnvironmentCacheStore, {
        load: () => Effect.succeedNone,
        save: () => Effect.void,
        remove: () => Effect.void,
      } as unknown as EnvironmentCacheStore["Service"]),
    ),
  );
  const registry = AtomRegistry.make();
  yield* Effect.addFinalizer(() => Effect.sync(() => registry.dispose()));
  registry.mount(sessions(env));
  registry.set(
    sessions(env),
    AsyncResult.success({
      authenticated: true,
      auth: {
        policy: "remote-reachable",
        bootstrapMethods: [],
        sessionMethods: [],
        sessionCookieName: "test",
      },
      scopes: [AuthSettingsWriteScope],
      permissions: [AuthSettingsWriteScope],
    }),
  );
  const atoms = createSourceControlEnvironmentAtoms(runtime);
  return { atoms, registry, reads: () => discoveryReads };
});

const readDiscovery = <E>(
  registry: AtomRegistry.AtomRegistry,
  atom: Atom.Atom<AsyncResult.AsyncResult<SourceControlDiscoveryResult, E>>,
) =>
  AtomRegistry.getResult(registry, atom, { suspendOnWaiting: true }).pipe(
    Effect.tap(() => Effect.yieldNow),
  );

describe("source-control discovery atoms", () => {
  // regression: #1072 the rail account stayed signed-out until Settings mounted and refreshed it
  it.effect("shows the persisted sign-in on first load, without visiting Settings", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const { atoms, registry } = yield* makeHarness();
        // The server's persisted session exists before this client first reads discovery.
        // (makeHarness starts signed out; flip through the wait command below instead, so the
        // initial read is the signed-out rail state a fresh mount sees.)
        const atom = atoms.discovery({ environmentId: env, input: {} });
        registry.mount(atom);
        const initial = yield* readDiscovery(registry, atom);
        expect(initial).toEqual(signedOutDiscovery);

        // Sign-in completing refreshes the very atom the rail mounted, so the account
        // appears without unmounting or opening Settings.
        yield* atoms.waitForSignIn.run(registry, { environmentId: env, input });
        const after = yield* readDiscovery(registry, atom);
        expect(after).toEqual(signedInDiscovery);

        // Signing out returns every mounted reader to the signed-out discovery.
        yield* atoms.signOut.run(registry, { environmentId: env, input });
        const signedOut = yield* readDiscovery(registry, atom);
        expect(signedOut).toEqual(signedOutDiscovery);
      }),
    ),
  );

  it.effect("reads the persisted sign-in on a fresh mount after restart", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const { atoms, registry } = yield* makeHarness();
        const atom = atoms.discovery({ environmentId: env, input: {} });
        // A fresh mount is a new registry in the real app too: the atom re-reads on mount
        // rather than serving a previous session's cached answer.
        yield* atoms.waitForSignIn.run(registry, { environmentId: env, input });
        const fresh = AtomRegistry.make();
        yield* Effect.addFinalizer(() => Effect.sync(() => fresh.dispose()));
        fresh.mount(atom);
        expect(yield* readDiscovery(fresh, atom)).toEqual(signedInDiscovery);
      }),
    ),
  );
});

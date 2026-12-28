import { assert, it } from "@effect/vitest";
import {
  EnvironmentId,
  PeerLinkError,
  type PeerLinkRequestAnswerInput,
  ThreadId,
  TurnItemId,
} from "@ortres/contracts";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as FetchHttpClient from "effect/http/FetchHttpClient";
import { RpcTest } from "effect/rpc";

import * as ServerConfig from "../config.ts";
import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as PeerLinkRequests from "../peer/PeerLinkRequests.ts";
import * as PeerLinks from "../peer/PeerLinks.ts";
import { descriptorOf } from "../peer/PeerLinks.testkit.ts";
import * as Sqlite from "../persistence/Sqlite.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdPeerLinks from "./OrtresdPeerLinks.ts";

const box = EnvironmentId.make("environment-box");
const at = DateTime.makeUnsafe("2030-01-01T00:00:00.000Z");
const answer: PeerLinkRequestAnswerInput = {
  threadId: ThreadId.make("thread:laptop"),
  turnItemId: TurnItemId.make("turn-item:one"),
  answer: { type: "decline" },
};
const unlinked = { removed: true, endedThere: true };

/** Which side did each thing asked of the two services. */
const run = Effect.fn("run")(function* (ortresdOwns: boolean, env: NodeJS.ProcessEnv = {}) {
  const calls: Array<string> = [];
  const did = <A>(call: string, value: A) =>
    Effect.sync(() => {
      calls.push(call);
      return value;
    });
  const links = Layer.mock(PeerLinks.PeerLinks)({
    names: did("names here", []),
    get: () => did("get here", Option.none()),
    list: did("list here", []),
    unlink: () => did("unlink here", unlinked),
    resolve: () =>
      Effect.fail(new PeerLinkError({ reason: "unknown_link", message: "Not linked here." })),
    recordOutcome: () => did("recordOutcome here", undefined),
    recordExpiry: () => did("recordExpiry here", undefined),
  });
  const requests = Layer.mock(PeerLinkRequests.PeerLinkRequests)({
    answer: () => did("answer here", undefined),
  });
  const client = yield* RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, {
    disableFatalDefects: true,
  }).pipe(
    Effect.provide(
      OrtresdInternal.OrtresdInternalRpcs.toLayer({
        ...OrtresdInternalTestkit.tableDeferrals,
        "internal.peerLinks.activate": ({ label }: { readonly label: string }) =>
          ortresdOwns
            ? did(`activate ${label} in ortresd`, null)
            : Effect.die({ _tag: "OrtresdDefer" }),
        "internal.peerLinks.list": () => did("list in ortresd", { links: [] }),
        "internal.peerLinks.unlink": () => did("unlink in ortresd", unlinked),
        "internal.peerLinks.resolve": () =>
          Effect.fail(new PeerLinkError({ reason: "expired", message: "The link expired." })),
        "internal.peerLinks.recordOutcome": () => did("recordOutcome in ortresd", null),
        "internal.peerLinks.recordExpiry": () => did("recordExpiry in ortresd", null),
        "internal.peerLinks.answerRequest": () => did("answer in ortresd", null),
      } as never),
    ),
  );
  const layerShared = Layer.merge(
    OrtresdPeerLinks.makeLayerOwner(env),
    Layer.succeed(OrtresdInternal.OrtresdInternal, client),
  ).pipe(
    Layer.provideMerge(Layer.succeed(OrtresdInternal.OrtresdInternal, client)),
    Layer.provide(
      Layer.mergeAll(
        Layer.succeed(ServerEnvironment.ServerEnvironment, {
          getEnvironmentId: Effect.succeed(EnvironmentId.make("environment-self")),
          getDescriptor: Effect.succeed(descriptorOf("environment-self", "Here")),
        }),
        ServerSettings.layerTest({ linkedEnvironmentsEnabled: true }),
        ManagedPolicy.layerTest(),
        Sqlite.layerMemory,
        FetchHttpClient.layer,
        ServerConfig.layerTest(process.cwd(), { prefix: "ortresd-peer-links-" }),
      ),
    ),
    Layer.provide(NodeServices.layer),
  );
  const refused = yield* Effect.gen(function* () {
    const peerLinks = yield* PeerLinks.PeerLinks;
    yield* peerLinks.names;
    yield* peerLinks.get(box);
    yield* peerLinks.list;
    assert.deepEqual(yield* peerLinks.unlink(box), unlinked);
    yield* peerLinks.recordOutcome(box, { error: null });
    yield* peerLinks.recordExpiry(box, at);
    yield* (yield* PeerLinkRequests.PeerLinkRequests).answer(answer);
    return yield* Effect.flip(peerLinks.resolve(box));
  }).pipe(
    Effect.provide(
      Layer.mergeAll(
        OrtresdPeerLinks.layerLinksOver(links),
        OrtresdPeerLinks.layerRequestsOver(requests),
      ).pipe(Layer.provide(layerShared)),
    ),
  );
  return { calls, refused };
});

const WRITES = ["list", "unlink", "recordOutcome", "recordExpiry", "answer"];

it.effect("leaves the links and the answers to ortresd once it takes over", () =>
  Effect.gen(function* () {
    const { calls, refused } = yield* run(true);
    // Both services share one owner, so ortresd is asked once.
    assert.deepEqual(
      calls.filter((call) => call.startsWith("activate")),
      ["activate Here in ortresd"],
    );
    assert.deepEqual(
      calls.filter((call) => !call.startsWith("activate")),
      ["names here", "get here", ...WRITES.map((call) => `${call} in ortresd`)],
    );
    assert.equal(refused.reason, "expired");
    assert.equal(refused.message, "The link expired.");
  }),
);

it.effect("keeps them here when ortresd defers", () =>
  Effect.gen(function* () {
    const { calls, refused } = yield* run(false);
    assert.deepEqual(calls, ["names here", "get here", ...WRITES.map((call) => `${call} here`)]);
    assert.equal(refused.reason, "unknown_link");
  }),
);

it.effect("keeps them here when this server trusts certificates ortresd does not", () =>
  Effect.gen(function* () {
    for (const env of [
      { NODE_EXTRA_CA_CERTS: "/etc/company.pem" },
      { NODE_USE_SYSTEM_CA: "1" },
      { NODE_OPTIONS: "--max-old-space-size=4096 --use-system-ca" },
    ]) {
      const { calls } = yield* run(true, env);
      assert.deepEqual(calls, ["names here", "get here", ...WRITES.map((call) => `${call} here`)]);
    }
  }),
);

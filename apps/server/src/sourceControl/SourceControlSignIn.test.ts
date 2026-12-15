import { SourceControlProviderKind, SourceControlSignInError } from "@ortres/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import type { SourceControlDriverInstance } from "@ortres/source-control-core/server/driver";
import { fakeSourceControlDriverInstance } from "@ortres/source-control-testing/fakeSourceControlDriver";

import * as SourceControlBuiltInDrivers from "./builtInDrivers.ts";
import * as SourceControlSignIn from "./SourceControlSignIn.ts";

const github = SourceControlProviderKind.make("github");

const signedInHost = () => {
  const signedOut: Array<string> = [];
  const signIn: SourceControlDriverInstance["signIn"] = {
    start: () => Effect.die("unused"),
    wait: () => Effect.die("unused"),
    cancel: () => Effect.void,
    signOut: (host) =>
      Effect.sync(() => {
        signedOut.push(host);
      }),
    access: () => Effect.succeed("signed-out"),
  };
  return {
    signedOut,
    drivers: Layer.succeed(SourceControlBuiltInDrivers.SourceControlDrivers, [
      {
        driver: { kind: github, definition: {} as never },
        instance: {
          ...fakeSourceControlDriverInstance("github"),
          signIn,
        } satisfies SourceControlDriverInstance,
      },
    ]),
  };
};

describe("SourceControlSignIn", () => {
  it.effect("signs out through the host's driver sign-in", () => {
    const { drivers, signedOut } = signedInHost();
    return Effect.gen(function* () {
      const signIn = yield* SourceControlSignIn.SourceControlSignIn;
      yield* signIn.signOut({ provider: github, host: "github.com" });
      expect(signedOut).toEqual(["github.com"]);
    }).pipe(Effect.provide(SourceControlSignIn.layer.pipe(Layer.provide(drivers))));
  });

  it.effect("refuses hosts this server cannot sign in to", () => {
    const { drivers, signedOut } = signedInHost();
    return Effect.gen(function* () {
      const signIn = yield* SourceControlSignIn.SourceControlSignIn;
      const failure = yield* Effect.flip(
        signIn.signOut({ provider: SourceControlProviderKind.make("gitlab"), host: "gitlab.com" }),
      );
      expect(failure).toBeInstanceOf(SourceControlSignInError);
      expect(failure.reason).toBe("unsupported");
      expect(signedOut).toEqual([]);
    }).pipe(Effect.provide(SourceControlSignIn.layer.pipe(Layer.provide(drivers))));
  });
});

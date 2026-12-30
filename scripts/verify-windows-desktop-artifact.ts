#!/usr/bin/env node

// Checks the signatures of a Windows desktop artifact, which a cross build cannot,
// and that its ortresd starts, on a Windows host.

import * as NodeRuntime from "@effect/platform-node/NodeRuntime";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";
import { Command, Flag } from "effect/cli";
import { ChildProcess } from "effect/process";

import {
  resolveDesktopProductName,
  verifyWindowsResourceSignatures,
} from "./build-desktop-artifact.ts";

class PackagedOrtresdStartError extends Schema.TaggedError<PackagedOrtresdStartError>()(
  "PackagedOrtresdStartError",
  { exitCode: Schema.Number },
) {
  override get message(): string {
    return `The packaged ortresd.exe could not print its version (exit code ${this.exitCode}).`;
  }
}

const checkOrtresdStarts = Effect.fn("checkOrtresdStarts")(function* (appDir: string) {
  const path = yield* Path.Path;
  const child = yield* ChildProcess.make(
    path.join(appDir, "resources", "ortresd", "ortresd.exe"),
    ["--without-node", "--version"],
    { stdout: "inherit", stderr: "inherit" },
  );
  const exitCode = yield* child.exitCode;
  if (exitCode !== 0) return yield* new PackagedOrtresdStartError({ exitCode });
});

const verifyWindowsDesktopArtifactCli = Command.make("verify-windows-desktop-artifact", {
  appDir: Flag.String("app-dir").pipe(
    Flag.withDescription("The electron-builder `win-<arch>-unpacked` directory."),
  ),
  buildVersion: Flag.String("build-version").pipe(
    Flag.withDescription("The artifact's build version."),
  ),
  expectSigned: Flag.Boolean("expect-signed").pipe(
    Flag.withDescription(
      "Also require a valid Authenticode signature on the app executable and the helper executables in resources/, ortresd included (Windows hosts).",
    ),
    Flag.withDefault(false),
  ),
}).pipe(
  Command.withDescription(
    "Verify that a Windows desktop artifact's ortresd starts, and its signatures.",
  ),
  Command.withHandler(({ appDir, buildVersion, expectSigned }) =>
    Effect.gen(function* () {
      const appExecutableName = `${resolveDesktopProductName(buildVersion)}.exe`;
      yield* checkOrtresdStarts(appDir);
      if (expectSigned) {
        yield* verifyWindowsResourceSignatures({ packagedAppDir: appDir, appExecutableName });
      }
      yield* Effect.log(`[verify-windows-desktop-artifact] ${appDir} passed.`);
    }),
  ),
);

// No import.meta.main guard: CI bundles this file into one module together with
// build-desktop-artifact.ts, whose own guard is defined false in that bundle.
Command.run(verifyWindowsDesktopArtifactCli, { version: "0.0.0" }).pipe(
  Effect.scoped,
  Effect.provide(Layer.mergeAll(Logger.layer([Logger.consolePretty()]), NodeServices.layer)),
  NodeRuntime.runMain,
);
